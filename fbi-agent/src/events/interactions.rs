use crate::cast::ToI64;
use serenity::{
    all::{
        ButtonStyle, CommandDataOptionValue, CommandInteraction, ComponentInteraction, Interaction,
    },
    builder::{
        AutocompleteChoice, CreateActionRow, CreateAutocompleteResponse, CreateButton,
        CreateInteractionResponse, CreateInteractionResponseFollowup,
        CreateInteractionResponseMessage, EditInteractionResponse,
    },
    client::Context,
};
use tracing::warn;

use crate::commands::voice_controls::{ClipPlayer, play_clip};
use crate::event_handler::Handler;

pub async fn interaction_create(_self: &Handler, ctx: Context, interaction: Interaction) {
    if (!_self.runtime.admits_work() && !_self.runtime.is_draining())
        || should_skip_interaction(_self, &interaction).await
    {
        return;
    }

    match interaction {
        Interaction::Ping(_) => {
            warn!("Unhandled interaction type: Ping");
        }
        Interaction::Command(application_command) => {
            record_command_executed(&ctx).await;

            // Acknowledge immediately: handlers may take seconds (voice
            // joins, archive downloads) and Discord only accepts the initial
            // response within ~3s. The real answer is delivered by editing
            // the deferred response once the work is done.
            if let Err(why) = application_command
                .create_response(
                    &ctx.http,
                    CreateInteractionResponse::Defer(
                        CreateInteractionResponseMessage::new().ephemeral(true),
                    ),
                )
                .await
            {
                warn!("Cannot defer slash command: {}", why);
                return;
            }

            let mut response_msg = EditInteractionResponse::new();

            match application_command.data.name.as_str() {
                "jam" => {
                    let (content, clip_id) = handle_jam(
                        &application_command,
                        &ctx,
                        &_self.database,
                        &_self.jam_cooldown,
                    )
                    .await;
                    response_msg = response_msg.content(content);
                    if let Some(cid) = clip_id {
                        let button = CreateButton::new(format!("jam_replay:{}", cid))
                            .label("Replay")
                            .style(ButtonStyle::Primary);
                        response_msg =
                            response_msg.components(vec![CreateActionRow::Buttons(vec![button])]);
                    }
                }
                "queue" => {
                    response_msg =
                        response_msg.content(handle_queue(&application_command, &ctx).await)
                }
                "skip" => {
                    response_msg =
                        response_msg.content(handle_skip(&application_command, &ctx).await)
                }
                "stop" => {
                    response_msg =
                        response_msg.content(handle_stop(&application_command, &ctx).await)
                }
                "join" => {
                    response_msg = response_msg
                        .content(handle_join(&application_command, &ctx, &_self.database).await)
                }
                "stamp" => {
                    response_msg = response_msg.content(
                        crate::commands::stamp::handle_stamp(
                            &application_command,
                            &ctx,
                            &_self.database,
                        )
                        .await,
                    )
                }
                "recording" => {
                    let reply = crate::commands::recording::handle_recording(
                        &application_command,
                        &ctx.cache,
                        &_self.database,
                    )
                    .await;
                    response_msg = response_msg
                        .content(reply.content)
                        .components(reply.components);
                }
                other => {
                    response_msg = response_msg.content(format!(
                        "Unknown application_command with the name {}",
                        other
                    ))
                }
            }

            if let Err(why) = application_command
                .edit_response(&ctx.http, response_msg)
                .await
            {
                warn!("Cannot edit deferred slash command response: {}", why);
            }
        }
        Interaction::Component(component) => {
            if let Some(clip_id) = component.data.custom_id.strip_prefix("jam_replay:") {
                let user_id = component.user.id.to_i64();
                // Defer first: replaying may download the clip from the
                // archive, which can exceed the 3s response window.
                if let Err(why) = component
                    .create_response(
                        &ctx.http,
                        CreateInteractionResponse::Defer(
                            CreateInteractionResponseMessage::new().ephemeral(true),
                        ),
                    )
                    .await
                {
                    warn!("Cannot defer replay button: {}", why);
                    return;
                }
                let content = replay_clip(
                    clip_id,
                    &component.guild_id,
                    &ctx,
                    &_self.database,
                    &_self.jam_cooldown,
                    user_id,
                )
                .await;
                if let Err(why) = component
                    .create_followup(
                        &ctx.http,
                        CreateInteractionResponseFollowup::new()
                            .content(content)
                            .ephemeral(true),
                    )
                    .await
                {
                    warn!("Cannot send replay followup: {}", why);
                }
            } else if let Some(guild_id) = component
                .data
                .custom_id
                .strip_prefix(crate::recording_notice::OPT_OUT_BUTTON_PREFIX)
            {
                let content = crate::commands::recording::opt_out_from_notice(
                    &_self.database,
                    guild_id,
                    component.user.id.to_i64(),
                )
                .await;
                if let Err(why) = component
                    .create_response(
                        &ctx.http,
                        CreateInteractionResponse::Message(
                            CreateInteractionResponseMessage::new()
                                .content(content)
                                .ephemeral(true),
                        ),
                    )
                    .await
                {
                    warn!("Cannot answer the recording opt-out button: {}", why);
                }
            } else if let Some(payload) = component
                .data
                .custom_id
                .strip_prefix(crate::commands::recording::CONFIRM_BUTTON_PREFIX)
            {
                let content = crate::commands::recording::confirm_from_button(
                    &ctx.cache,
                    &_self.database,
                    payload,
                    component.user.id,
                )
                .await;
                close_prompt(&ctx, &component, content).await;
            } else if component.data.custom_id == crate::commands::recording::CANCEL_BUTTON_ID {
                close_prompt(&ctx, &component, "Cancelled. Nothing changed.".to_string()).await;
            } else {
                warn!(
                    "Unhandled interaction type: Component (id={})",
                    component.data.custom_id
                );
            }
        }
        Interaction::Autocomplete(autocomplete) => {
            let focused_value = autocomplete
                .data
                .autocomplete()
                .map(|a| a.value)
                .unwrap_or("");

            let choices = match autocomplete.data.name.as_str() {
                "jam" => match autocomplete.guild_id {
                    Some(guild_id) => {
                        get_clip_choices(
                            focused_value,
                            &ctx,
                            &_self.database,
                            guild_id,
                            autocomplete.user.id,
                        )
                        .await
                    }
                    None => Vec::new(),
                },
                "recording" => {
                    crate::commands::recording::server_choices(
                        &ctx.cache,
                        &_self.database,
                        autocomplete.user.id,
                        autocomplete.guild_id,
                        autocomplete
                            .data
                            .options
                            .first()
                            .map(|option| option.name.as_str()),
                        focused_value,
                    )
                    .await
                }
                other => {
                    warn!("Unhandled interaction type: Autocomplete (name={})", other);
                    return;
                }
            };

            if let Err(why) = autocomplete
                .create_response(
                    &ctx.http,
                    CreateInteractionResponse::Autocomplete(
                        CreateAutocompleteResponse::new().set_choices(choices),
                    ),
                )
                .await
            {
                warn!("Cannot respond to autocomplete: {}", why);
            }
        }
        Interaction::Modal(modal) => {
            warn!(
                "Unhandled interaction type: Modal (id={})",
                modal.data.custom_id
            );
        }
        _ => {
            warn!("Unhandled unknown interaction type");
        }
    }
}

/// Replaces a confirmation prompt with its outcome, taking the buttons away so
/// it can't be answered twice.
async fn close_prompt(ctx: &Context, component: &ComponentInteraction, content: String) {
    if let Err(why) = component
        .create_response(
            &ctx.http,
            CreateInteractionResponse::UpdateMessage(
                CreateInteractionResponseMessage::new()
                    .content(content)
                    .components(Vec::new()),
            ),
        )
        .await
    {
        warn!("Cannot answer the recording confirmation: {}", why);
    }
}

async fn record_command_executed(ctx: &Context) {
    let data = ctx.data.read().await;
    if let Some(metrics) = data.get::<crate::BotMetricsKey>() {
        metrics.record_command_executed();
    }
}

async fn should_skip_interaction(handler: &Handler, interaction: &Interaction) -> bool {
    let guild_id = match interaction {
        Interaction::Command(command) => command.guild_id,
        Interaction::Component(component) => component.guild_id,
        Interaction::Autocomplete(autocomplete) => autocomplete.guild_id,
        Interaction::Modal(modal) => modal.guild_id,
        _ => None,
    };

    // Autocomplete also needs one Discord response, without a business mutation.
    let claim = crate::database::runtime::claim_interaction(
        &handler.database,
        &handler.runtime,
        guild_id,
        interaction.id().to_i64(),
    );
    match tokio::time::timeout(std::time::Duration::from_secs(1), claim).await {
        Ok(Ok(won)) => !won,
        Ok(Err(e)) => {
            warn!(error=%e,"interaction claim failed");
            true
        }
        Err(_) => {
            warn!("interaction claim timed out");
            true
        }
    }
}

/// Read the database and return up to 25 choices matching `query`.
async fn get_clip_choices(
    query: &str,
    ctx: &Context,
    pool: &sqlx::Pool<sqlx::Postgres>,
    guild_id: serenity::model::prelude::GuildId,
    user_id: serenity::model::prelude::UserId,
) -> Vec<AutocompleteChoice> {
    let choices = async {
        let access = crate::permissions::access(&ctx.cache, pool, guild_id, user_id).await?;
        let listening = crate::permissions::Listening::of(access.as_ref());
        crate::database::clips::autocomplete_clip_choices(
            pool,
            guild_id.to_i64(),
            query,
            &listening,
        )
        .await
    };
    match choices.await {
        Ok(rows) => rows
            .into_iter()
            .map(|row| AutocompleteChoice::new(row.name, row.clip_id))
            .collect(),
        Err(err) => {
            warn!(
                guild_id = guild_id.get(),
                query, "clip autocomplete lookup failed: {}", err
            );
            vec![AutocompleteChoice::new(
                "Search temporarily unavailable",
                "__db_unavailable__",
            )]
        }
    }
}

async fn handle_jam(
    application_command: &CommandInteraction,
    ctx: &Context,
    pool: &sqlx::Pool<sqlx::Postgres>,
    cooldown: &crate::cooldown::JamCooldown,
) -> (String, Option<String>) {
    let clip_name = application_command.data.options.first().and_then(|o| {
        if let CommandDataOptionValue::String(s) = &o.value {
            Some(s.clone())
        } else {
            None
        }
    });

    let clip_name = match clip_name {
        Some(f) => f,
        None => {
            warn!("Jam command missing clip name");
            return ("Please provide a clip name.".to_string(), None);
        }
    };

    let manager = match songbird::get(ctx).await {
        Some(m) => m,
        None => {
            warn!("Songbird manager not found");
            return ("Voice system is not configured.".to_string(), None);
        }
    };
    let media_archive = match crate::media_archive::from_ctx(ctx).await {
        Some(archive) => archive,
        None => {
            warn!("Media archive state not found");
            return ("Voice system is not configured.".to_string(), None);
        }
    };

    let guild_id = match application_command.guild_id {
        Some(id) => id,
        None => {
            warn!("Command not in a server");
            return (
                "This command can only be used in a server.".to_string(),
                None,
            );
        }
    };

    let user_id = application_command.user.id.to_i64();
    let player = ClipPlayer {
        pool,
        media_archive: &media_archive,
        manager: &manager,
        cache: &ctx.cache,
        cooldown,
    };
    match play_clip(&player, guild_id, &clip_name, user_id).await {
        Ok(msg) => (msg, Some(clip_name)),
        Err(e) => {
            warn!("Failed to play clip: {}", e);
            (e.user_message(), None)
        }
    }
}

async fn replay_clip(
    clip_id: &str,
    guild_id: &Option<serenity::model::prelude::GuildId>,
    ctx: &Context,
    pool: &sqlx::Pool<sqlx::Postgres>,
    cooldown: &crate::cooldown::JamCooldown,
    user_id: i64,
) -> String {
    let manager = match songbird::get(ctx).await {
        Some(m) => m,
        None => return "Voice system is not configured.".to_string(),
    };
    let Some(media_archive) = crate::media_archive::from_ctx(ctx).await else {
        return "Voice system is not configured.".to_string();
    };

    let guild_id = match guild_id {
        Some(id) => *id,
        None => return "This command can only be used in a server.".to_string(),
    };

    let player = ClipPlayer {
        pool,
        media_archive: &media_archive,
        manager: &manager,
        cache: &ctx.cache,
        cooldown,
    };
    match play_clip(&player, guild_id, clip_id, user_id).await {
        Ok(msg) => msg,
        Err(e) => {
            warn!("Failed to replay clip: {}", e);
            e.user_message()
        }
    }
}

async fn handle_queue(application_command: &CommandInteraction, ctx: &Context) -> String {
    let manager = match songbird::get(ctx).await {
        Some(m) => m,
        None => return "Voice system is not configured.".to_string(),
    };

    let guild_id = match application_command.guild_id {
        Some(id) => id,
        None => return "This command can only be used in a server.".to_string(),
    };

    crate::commands::voice_controls::queue(&manager, guild_id).await
}

async fn handle_skip(application_command: &CommandInteraction, ctx: &Context) -> String {
    let manager = match songbird::get(ctx).await {
        Some(m) => m,
        None => return "Voice system is not configured.".to_string(),
    };

    let guild_id = match application_command.guild_id {
        Some(id) => id,
        None => return "This command can only be used in a server.".to_string(),
    };

    crate::commands::voice_controls::skip(&manager, guild_id).await
}

async fn handle_stop(application_command: &CommandInteraction, ctx: &Context) -> String {
    let manager = match songbird::get(ctx).await {
        Some(m) => m,
        None => return "Voice system is not configured.".to_string(),
    };

    let guild_id = match application_command.guild_id {
        Some(id) => id,
        None => return "This command can only be used in a server.".to_string(),
    };

    crate::commands::voice_controls::stop(&manager, guild_id).await
}

async fn handle_join(
    application_command: &CommandInteraction,
    ctx: &Context,
    pool: &sqlx::Pool<sqlx::Postgres>,
) -> String {
    let guild_id = match application_command.guild_id {
        Some(id) => id,
        None => return "This command can only be used in a server.".to_string(),
    };

    crate::commands::voice_controls::join(pool, ctx, guild_id, application_command.user.id).await
}

use actix_web::web;

pub mod bot_log;
pub mod cooldowns;
pub mod keep_allowances;
pub mod permission_rules;
pub mod recording_policy;
pub mod voice_settings;

/// Register all guild admin routes on the given Actix service config.
pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.service(cooldowns::get_guild_cooldown)
        .service(cooldowns::set_guild_cooldown)
        .service(cooldowns::list_user_overrides)
        .service(cooldowns::set_user_override)
        .service(cooldowns::delete_user_override)
        .service(voice_settings::get_voice_settings)
        .service(voice_settings::put_voice_settings)
        .service(voice_settings::delete_voice_settings)
        .service(recording_policy::get_recording_policy)
        .service(recording_policy::put_recording_policy)
        .service(permission_rules::get_permission_rules)
        .service(permission_rules::put_permission_rule)
        .service(permission_rules::explain_access)
        .service(bot_log::get_bot_log)
        .service(keep_allowances::get_keep_allowances)
        .service(keep_allowances::put_keep_allowance);
}

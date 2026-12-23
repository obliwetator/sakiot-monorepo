use actix_web::{App, HttpResponse, HttpServer, Responder, web};
use std::error::Error;
use web_server::http_metrics::HttpMetrics;
use web_server::telemetry::{init_stderr_logging, init_telemetry};

use web_server::audio::{LiveIndexes, WaveformProgressContainer, spawn_cache_reaper};
use web_server::auth::{AccessKeys, AuthMiddleware};
use web_server::config::Config;
use web_server::errors::api_not_found;
use web_server::fbi_agent_registry::AgentGrpcRegistry;
use web_server::health::{HealthState, spawn_monitor};
use web_server::media_archive::{
    MediaArchive, run_media_command, spawn_archive_worker, spawn_local_cleanup,
};
use web_server::media_jobs::spawn_worker as spawn_media_worker;
use web_server::operators::run_operators_command;
use web_server::realtime::Hub;
use web_server::recording_deletion::{DeletionPolicy, spawn_worker as spawn_deletion_worker};
use web_server::security_headers::SecurityHeaders;

use std::collections::HashMap;
use tokio::sync::RwLock;

async fn not_found() -> impl Responder {
    let html = include_str!("../404.html");

    HttpResponse::NotFound()
        .content_type("text/html; charset=utf-8")
        .body(html)
}

/// SIGTERM (systemd stop) or Ctrl-C.
async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = terminate.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
            Err(error) => {
                tracing::warn!(%error, "SIGTERM handler unavailable; only Ctrl-C stops the server");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[actix_web::main]
async fn main() -> Result<(), Box<dyn Error>> {
    dotenvy::dotenv().ok();
    // Dependencies that still log through the `log` crate (actix, sqlx) are
    // forwarded into tracing. Warn keeps actix's per-request info lines out.
    let _ = tracing_log::LogTracer::builder()
        .with_max_level(tracing_log::log::LevelFilter::Warn)
        .init();

    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments
        .first()
        .is_some_and(|argument| argument == "media")
    {
        let telemetry_port = std::env::var("PORT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(8900);
        init_telemetry(telemetry_port);
        run_media_command(&arguments[1..])
            .await
            .map_err(|error| -> Box<dyn Error> { error })?;
        return Ok(());
    }

    if arguments
        .first()
        .is_some_and(|argument| argument == "operators")
    {
        init_stderr_logging();
        run_operators_command(&arguments[1..])
            .await
            .map_err(|error| -> Box<dyn Error> { error })?;
        return Ok(());
    }

    if arguments
        .first()
        .is_some_and(|argument| argument == "compose-worker")
    {
        // Without a subscriber the child's failure reasons were silently dropped.
        init_stderr_logging();
        let result = web_server::clip_editor::run_compose_worker_command(&arguments[1..]).await;
        if let Err(error) = &result {
            tracing::error!(?error, "composition child stopped");
        }
        // Do not let runtime shutdown wait for an abandoned spawn_blocking DSP
        // task. The supervisor kills this child's entire process group on exit.
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    let cfg = Config::from_env()?;
    #[cfg(feature = "loadtest")]
    // Only one simulator may own fixture guilds on a shared database.
    // The standby web server of a staging cutover runs without it, and still
    // needs dev login and the ordinary media workers.
    let loadtest_state = if web_server::config::loadtest_enabled()? {
        Some(web_server::loadtest::init(&cfg)?)
    } else {
        None
    };
    let deletion_policy = DeletionPolicy {
        allow_permanent: cfg.recording_permanent_delete_enabled,
    };
    let media_archive = MediaArchive::from_env().await?;
    init_telemetry(cfg.port);
    #[cfg(feature = "loadtest")]
    if loadtest_state.is_none() {
        tracing::info!("load-test routes and synthetic agent disabled");
    }
    if deletion_policy.allow_permanent {
        tracing::warn!(
            "permanent recording deletion enabled: managers' mode=permanent requests and speakers' erasures past their grace period are purged"
        );
    }

    // Periodically delete stale mix, silence-free and waveform caches.
    spawn_cache_reaper();

    let waveform_progress = web::Data::new(WaveformProgressContainer(RwLock::new(HashMap::new())));
    let live_indexes = web::Data::new(LiveIndexes::default());
    let agent_grpc_registry = web::Data::new(AgentGrpcRegistry::new(
        &cfg.grpc_address,
        cfg.fbi_agent_registry_secret.clone(),
    ));

    let pool = web_server::db_pool_metrics::pool_options()
        .max_connections(cfg.db_max_connections)
        .connect(&cfg.database_url)
        .await?;
    web_server::db_pool_metrics::observe(&pool);

    let realtime_hub = web::Data::new(Hub::new(pool.clone()));
    let shutdown_hub = realtime_hub.clone();
    web_server::realtime::observe(&realtime_hub.clone().into_inner());
    let realtime_tasks =
        web_server::realtime::spawn_listener(&pool, realtime_hub.clone().into_inner());

    let compose_worker = web_server::clip_editor::spawn_compose_worker(pool.clone());
    let media_worker = spawn_media_worker(pool.clone(), media_archive.clone());
    let deletion_worker =
        spawn_deletion_worker(pool.clone(), media_archive.clone(), deletion_policy);
    let archive_workers = spawn_archive_worker(pool.clone(), media_archive.clone());
    spawn_local_cleanup(pool.clone(), media_archive.clone());
    let mut worker_handles = vec![
        ("composition", compose_worker.abort_handle()),
        ("media", media_worker.abort_handle()),
        ("recording_deletion", deletion_worker.abort_handle()),
    ];
    for (index, worker) in archive_workers.iter().enumerate() {
        worker_handles.push((
            if index == 0 {
                "archive_reconcile"
            } else {
                "archive_upload"
            },
            worker.abort_handle(),
        ));
    }
    let health_state = HealthState {
        workers: worker_handles,
        archive_enabled: media_archive.enabled(),
    };
    let health_monitor = spawn_monitor(pool.clone(), health_state.clone());
    let health_data = web::Data::new(health_state);

    let keys = web::Data::new(AccessKeys {
        access_encode: jsonwebtoken::EncodingKey::from_secret(cfg.access_secret.as_bytes()),
        refresh_encode: jsonwebtoken::EncodingKey::from_secret(cfg.refresh_secret.as_bytes()),
        access_decode: jsonwebtoken::DecodingKey::from_secret(cfg.access_secret.as_bytes()),
        refresh_decode: jsonwebtoken::DecodingKey::from_secret(cfg.refresh_secret.as_bytes()),
    });

    let host = cfg.host.clone();
    let port = cfg.port;
    let server_timing_header = cfg.server_timing_header;
    let api_docs = cfg.api_docs;
    let cfg_data = web::Data::new(cfg);
    let discord_http_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;

    // The main runtime runs the background workers; each HTTP worker below
    // runs on its own single-threaded runtime.
    web_server::runtime_metrics::observe_current("main".to_string());
    web_server::process_metrics::observe();
    web_server::telemetry::start_failure_counters_at_zero();
    let server = HttpServer::new(move || {
        web_server::runtime_metrics::observe_current(
            std::thread::current()
                .name()
                .unwrap_or("http-worker")
                .to_string(),
        );
        let cors = web_server::cors::cors(cfg_data.clone());

        let api_scope = web::scope("/api")
            .wrap(AuthMiddleware)
            .default_service(web::route().to(api_not_found))
            .configure(web_server::auth::configure)
            .configure(web_server::user::configure)
            .configure(web_server::media_jobs::configure)
            .configure(web_server::clip_editor::configure)
            .configure(web_server::clips::configure)
            .configure(web_server::stamps::configure)
            .configure(web_server::audio::configure)
            .configure(web_server::members::configure)
            .configure(web_server::presence::configure)
            .configure(web_server::admin::configure)
            .configure(web_server::operators::configure)
            .configure(web_server::recording_deletion::configure)
            .configure(web_server::keeping::configure)
            .configure(web_server::recording_opt_out::configure)
            .configure(web_server::recording_privacy::configure)
            .configure(web_server::realtime::configure);
        #[cfg(feature = "loadtest")]
        let api_scope = match &loadtest_state {
            Some(state) => api_scope.service(web_server::loadtest::scope(state.clone())),
            None => api_scope,
        };

        let (json_config, path_config, query_config) = web_server::errors::extractor_configs();
        App::new()
            .app_data(json_config)
            .app_data(path_config)
            .app_data(query_config)
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(discord_http_client.clone()))
            .app_data(web::Data::new(media_archive.clone()))
            .app_data(web::Data::new(deletion_policy))
            .app_data(waveform_progress.clone())
            .app_data(live_indexes.clone())
            .app_data(agent_grpc_registry.clone())
            .app_data(keys.clone())
            .app_data(cfg_data.clone())
            .app_data(health_data.clone())
            .app_data(realtime_hub.clone())
            .configure(web_server::health::configure)
            .service(api_scope)
            .configure(web_server::fbi_agent_registry::configure)
            .configure(|service_config| {
                if api_docs {
                    web_server::openapi::configure(service_config);
                }
            })
            .default_service(web::route().to(not_found))
            // Wraps execute outermost-first on request (reverse registration order).
            // Request flow: SecurityHeaders -> Cors -> HttpMetrics -> AuthMiddleware -> handler
            // Response flow: handler -> AuthMiddleware -> HttpMetrics -> Cors -> SecurityHeaders
            // SecurityHeaders outermost: covers CORS preflights and 404/5xx.
            // Cors short-circuits preflights before metrics.
            // HttpMetrics innermost at app level: measures handler+auth latency only.
            .wrap(HttpMetrics {
                server_timing_header,
            })
            .wrap(cors)
            .wrap(SecurityHeaders)
    })
    .bind((host.as_str(), port))?
    // Signals are handled below so open WebSockets close before the server
    // drains. actix's own handler would wait up to its 30 s shutdown timeout
    // for every open socket, stalling each restart.
    .disable_signals()
    .shutdown_timeout(5)
    .run();

    let server_handle = server.handle();
    let shutdown = tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        tracing::info!("shutting down; closing realtime sockets");
        shutdown_hub.close_all(web_server::realtime::protocol::CLOSE_SERVICE_RESTART);
        // In-flight HTTP requests get the 5 s shutdown_timeout.
        server_handle.stop(true).await;
    });

    let result = server.await;
    shutdown.abort();
    for task in realtime_tasks {
        task.abort();
    }
    compose_worker.abort();
    let _ = compose_worker.await;
    media_worker.abort();
    let _ = media_worker.await;
    deletion_worker.abort();
    let _ = deletion_worker.await;
    for worker in archive_workers {
        worker.abort();
        let _ = worker.await;
    }
    health_monitor.abort();
    let _ = health_monitor.await;
    result?;
    Ok(())
}

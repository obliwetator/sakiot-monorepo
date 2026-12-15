use crate::Custom;
use std::net::{AddrParseError, SocketAddr};
use tokio::sync::watch;
use tonic::transport::Server;
use tracing::info;

pub mod proto {
    pub use sakiot_proto::fbi_agent::*;
}

mod admin;
mod auth;
mod jammer;

#[derive(Clone)]
pub struct FbiAgentGrpc {
    data_cache: Custom,
}

impl FbiAgentGrpc {
    pub fn new(data_cache: Custom) -> Self {
        Self { data_cache }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum GrpcServerError {
    #[error("invalid gRPC address")]
    InvalidAddress(#[source] AddrParseError),
    #[error("FBI_AGENT_REGISTRY_SECRET is required: release builds refuse unauthenticated gRPC")]
    MissingSecret,
    #[error("failed to bind gRPC listener")]
    Bind(#[source] std::io::Error),
    #[error("gRPC server failed")]
    Serve(#[source] tonic::transport::Error),
}

pub(crate) fn spawn_server(
    data_cache: Custom,
    shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<Result<(), GrpcServerError>> {
    tokio::spawn(async move {
        let addr: SocketAddr = crate::config::grpc_addr()
            .parse()
            .map_err(GrpcServerError::InvalidAddress)?;
        let auth =
            auth::RequireSecret::resolve(crate::config::internal_secret(), cfg!(debug_assertions))?;

        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(GrpcServerError::Bind)?;
        serve(data_cache, listener, auth, shutdown_rx).await
    })
}

async fn serve(
    data_cache: Custom,
    listener: tokio::net::TcpListener,
    auth: auth::RequireSecret,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<(), GrpcServerError> {
    let addr = listener.local_addr().map_err(GrpcServerError::Bind)?;
    let (reporter, health) = tonic_health::server::health_reporter();
    use tonic_health::ServingStatus;
    reporter
        .set_service_status("", ServingStatus::NotServing)
        .await;
    let runtime = data_cache.runtime.clone();
    runtime.admission().grpc = true;
    runtime.check_now.notify_one();
    let jammer = FbiAgentGrpc::new(data_cache);
    info!("gRPC server listening on {}", addr);

    Server::builder()
        .add_service(health)
        .add_service(proto::jammer_server::JammerServer::with_interceptor(
            jammer.clone(),
            auth.clone(),
        ))
        .add_service(proto::admin_server::AdminServer::with_interceptor(
            jammer, auth,
        ))
        .serve_with_incoming_shutdown(
            tokio_stream::wrappers::TcpListenerStream::new(listener),
            async move {
                let mut rx = shutdown_rx;
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
                let mut serving = false;
                while !*rx.borrow() {
                    tokio::select! {
                        _=tick.tick()=>{},
                        _=runtime.changed()=>{},
                        changed=rx.changed()=>{if changed.is_err(){break;}}
                    }
                    let current = runtime.admits_work();
                    if current != serving {
                        reporter
                            .set_service_status(
                                "",
                                if current {
                                    ServingStatus::Serving
                                } else {
                                    ServingStatus::NotServing
                                },
                            )
                            .await;
                        serving = current;
                    }
                }
                runtime.admission().grpc = false;
            },
        )
        .await
        .map_err(GrpcServerError::Serve)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{BotRole, RuntimeConfig, RuntimeState};
    use std::{sync::Arc, time::Duration};
    use tonic_health::pb::{
        HealthCheckRequest, health_check_response::ServingStatus, health_client::HealthClient,
    };

    fn authorized<T>(message: T) -> tonic::Request<T> {
        let mut req = tonic::Request::new(message);
        req.metadata_mut().insert(
            sakiot_proto::INTERNAL_SECRET_HEADER,
            "fixture".parse().unwrap(),
        );
        req
    }

    #[sqlx::test(migrations = "../sakiot-db/migrations")]
    async fn health_is_public_but_internal_rpcs_require_auth_and_admission(
        pool: sqlx::PgPool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let runtime = RuntimeState::new(RuntimeConfig {
            instance_id: "rpc".into(),
            grpc_address: Some(addr.to_string()),
            initial_role: BotRole::Active,
            drain_timeout: Duration::from_secs(1),
            pod_name: None,
            release_id: None,
            image_revision: None,
        });
        let (projections, _) = crate::projections::Projections::new(pool.clone(), runtime.clone());
        let custom = Custom::new(
            Arc::new(serenity::client::Cache::new()),
            Default::default(),
            pool.clone(),
            Default::default(),
            runtime.clone(),
            Default::default(),
            projections,
        );
        let (shutdown, rx) = watch::channel(false);
        let auth = auth::RequireSecret::resolve(Some("fixture".into()), false)?;
        let task = tokio::spawn(serve(custom, listener, auth, rx));
        let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))?
            .connect()
            .await?;
        let mut health = HealthClient::new(channel.clone());
        let mut admin = proto::admin_client::AdminClient::new(channel.clone());
        let mut jammer = proto::jammer_client::JammerClient::new(channel);
        let mut states = health
            .watch(HealthCheckRequest::default())
            .await?
            .into_inner();
        assert_eq!(
            states.message().await?.unwrap().status(),
            ServingStatus::NotServing
        );
        assert_eq!(
            admin
                .get_drain_status(proto::Empty {})
                .await
                .unwrap_err()
                .code(),
            tonic::Code::Unauthenticated
        );
        assert_eq!(
            jammer
                .jam_it(proto::JamData::default())
                .await
                .unwrap_err()
                .code(),
            tonic::Code::Unauthenticated
        );
        assert_eq!(
            admin
                .get_drain_status(authorized(proto::Empty {}))
                .await
                .unwrap_err()
                .code(),
            tonic::Code::Unavailable
        );
        let jam = proto::JamData {
            guild_id: 1,
            ..Default::default()
        };
        assert_eq!(
            jammer.jam_it(authorized(jam)).await.unwrap_err().code(),
            tonic::Code::Unavailable
        );
        runtime.gateway(true);
        runtime.admission().cache = true;
        crate::database::runtime::heartbeat(&pool, &runtime, true, &[]).await?;
        let deadline = Duration::from_secs(5);
        assert_eq!(
            tokio::time::timeout(deadline, states.message())
                .await??
                .unwrap()
                .status(),
            ServingStatus::Serving
        );
        let status = admin
            .get_drain_status(authorized(proto::Empty {}))
            .await?
            .into_inner();
        assert_eq!(status.instance_id, "rpc");
        admin
            .start_drain(authorized(proto::DrainRequest::default()))
            .await?;
        assert_eq!(
            tokio::time::timeout(deadline, states.message())
                .await??
                .unwrap()
                .status(),
            ServingStatus::NotServing
        );
        admin
            .cancel_drain(authorized(proto::DrainRequest::default()))
            .await?;
        assert!(!runtime.admits_work());
        crate::database::runtime::heartbeat(&pool, &runtime, true, &[]).await?;
        assert!(runtime.maintains_caches());
        drop(states);
        shutdown.send(true)?;
        tokio::time::timeout(deadline, task).await???;
        Ok(())
    }
}

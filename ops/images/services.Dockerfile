FROM rust:1.96.0-bookworm@sha256:5e2214abe154fe26e39f64488952e5c991eeed1d6d6da7cc8381ae83927f0cfc AS compiler
RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake=3.25.1-1 protobuf-compiler=3.21.12-3+deb12u1
WORKDIR /src
COPY . .
ENV SQLX_OFFLINE=true
ARG CARGO_BUILD_JOBS=4

FROM compiler AS build-bot
ARG VARIANT
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    case "$VARIANT" in production) flags= ;; staging) flags=--features=loadtest ;; *) exit 1 ;; esac && \
    cargo build --release --locked --no-default-features -p fbi-agent --bin fbi_agent $flags && \
    cp target/release/fbi_agent /fbi_agent

FROM compiler AS build-web
ARG VARIANT
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    case "$VARIANT" in production) flags= ;; staging) flags=--features=dev-login ;; *) exit 1 ;; esac && \
    cargo build --release --locked --no-default-features -p web-server --bin web_server $flags && \
    cp target/release/web_server /web_server

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && \
    rm -rf /var/lib/apt/lists/*
ENV SAKIOT_DATA_DIR=/data
WORKDIR /data
USER 10001:10001

FROM runtime AS bot
COPY --from=build-bot /fbi_agent /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/fbi_agent"]

FROM runtime AS web
USER root
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg && \
    rm -rf /var/lib/apt/lists/*
COPY --from=build-web /web_server /usr/local/bin/
USER 10001:10001
ENV HOST=0.0.0.0 PORT=8900
EXPOSE 8900
ENTRYPOINT ["/usr/local/bin/web_server"]

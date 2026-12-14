FROM rust:1.96.0-bookworm@sha256:5e2214abe154fe26e39f64488952e5c991eeed1d6d6da7cc8381ae83927f0cfc AS compiler
COPY scripts/sqlx-cli-version /sqlx-cli-version
ARG CARGO_BUILD_JOBS=3
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo install sqlx-cli --bin sqlx --version "=$(cat /sqlx-cli-version)" --locked \
        --no-default-features --features postgres,rustls

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
COPY --from=compiler /usr/local/cargo/bin/sqlx /usr/local/bin/
COPY sakiot-db/migrations/ /migrations/
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/sqlx", "migrate", "run", "--source", "/migrations"]

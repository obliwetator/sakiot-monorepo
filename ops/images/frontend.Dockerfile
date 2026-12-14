FROM oven/bun:1.3.14@sha256:e10577f0db68676a7024391c6e5cb4b879ebd17188ab750cf10024a6d700e5c4 AS bun
FROM node:24-bookworm-slim@sha256:115c0283a4266dd3efe6c0cd3841738842d8fd66fb8b4fd2eebbaee2ff7d27b8 AS node
FROM rust:1.96.0-bookworm@sha256:5e2214abe154fe26e39f64488952e5c991eeed1d6d6da7cc8381ae83927f0cfc AS build
COPY --from=bun /usr/local/bin/bun /usr/local/bin/
COPY --from=node /usr/local/bin/node /usr/local/bin/
ARG CARGO_BUILD_JOBS=3
WORKDIR /src/sakiot-stage
COPY sakiot-dsp/wasm-bindgen-cli-version /bindgen-version
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    rustup target add wasm32-unknown-unknown && \
    cargo install wasm-bindgen-cli --locked --version "=$(cat /bindgen-version)"
COPY sakiot-stage/bun.lock sakiot-stage/package.json ./
RUN bun install --frozen-lockfile
COPY . /src/
ARG REVISION
ENV VITE_API_URL=/api/
RUN test -n "$REVISION" && SAKIOT_COMMIT_SHA="$REVISION" SAKIOT_BUNDLE_VERSION="$REVISION" bun run build:bundle \
    && bun test src

FROM nginx:stable-alpine@sha256:83cc137be6094da4a311e2882a048eb15d463ff06250f4c05dd611d27468bdce
COPY ops/images/nginx.conf /etc/nginx/nginx.conf
COPY --from=build /src/sakiot-stage/dist/ /site/
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["nginx", "-g", "daemon off;"]

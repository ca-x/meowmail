# syntax=docker/dockerfile:1.7

FROM node:26.12.1-bookworm-slim AS web-builder

WORKDIR /src/web
ENV NPM_CONFIG_REGISTRY=https://registry.npmjs.org/ \
    NPM_CONFIG_REPLACE_REGISTRY_HOST=always
COPY web/package.json web/package-lock.json ./
RUN npm install --global npm@12.0.1 --ignore-scripts
RUN --mount=type=cache,target=/root/.npm,sharing=locked \
    npm ci --ignore-scripts
COPY web/ ./
RUN npm run build

FROM rust:1.100.1-bookworm AS rust-builder

WORKDIR /src
ENV RUSTUP_TOOLCHAIN=1.101.0
RUN rustup toolchain install 1.101.0 --profile minimal
COPY . ./
COPY --from=web-builder /src/web/dist /src/web/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked && \
    cp target/release/meowmail /tmp/meowmail

FROM debian:bookworm-slim AS runtime

ARG VERSION=dev
ARG BUILD_TIME=unknown
ARG GIT_COMMIT=unknown

LABEL org.opencontainers.image.title="Meowmail" \
      org.opencontainers.image.description="妙邮 — a self-hosted multi-account Web mail client" \
      org.opencontainers.image.source="https://github.com/ca-x/meowmail" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.created="${BUILD_TIME}" \
      org.opencontainers.image.revision="${GIT_COMMIT}"

RUN apt-get update && \
    apt-get install --yes --no-install-recommends ca-certificates curl && \
    rm -rf /var/lib/apt/lists/* && \
    groupadd --gid 10001 meowmail && \
    useradd --uid 10001 --gid 10001 --no-create-home \
      --home-dir /nonexistent --shell /usr/sbin/nologin meowmail && \
    install -d -o 10001 -g 10001 -m 0700 /data

COPY --from=rust-builder --chown=10001:10001 /tmp/meowmail /usr/local/bin/meowmail

WORKDIR /
VOLUME ["/data"]
EXPOSE 8080
STOPSIGNAL SIGTERM
USER 10001:10001
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD ["curl", "--fail", "--silent", "--show-error", "http://127.0.0.1:8080/api/v1/health"]
ENTRYPOINT ["/usr/local/bin/meowmail"]

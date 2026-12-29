# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
        pkg-config libclang-dev clang \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY migrations ./migrations
# `integrate` embeds the Agent Skill with include_str!.
COPY skills ./skills

# `sqlx::migrate!` embeds the migrations at compile time; there are no
# compile-time `query!` macros, so no live database is needed to build.
ENV SQLX_OFFLINE=true
RUN cargo build --release --locked --package sfoltire-gateway

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home sfoltire

COPY --from=builder /src/target/release/sfoltire /usr/local/bin/sfoltire

USER sfoltire
EXPOSE 8083
ENV SFOLTIRE_BIND=0.0.0.0:8083
ENV SFOLTIRE_IN_DOCKER=1
ENTRYPOINT ["/usr/local/bin/sfoltire"]
CMD ["serve"]

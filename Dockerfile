# ---- build stage ----------------------------------------------------------
FROM rust:1.93-slim-bookworm AS builder

WORKDIR /app

# SQLite is compiled in from source (bundled libsqlite3), so a C compiler is all we need.
RUN apt-get update \
    && apt-get install -y --no-install-recommends gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY migrations ./migrations
# Templates and static assets are embedded at compile time by Askama and shipped for ServeDir.
COPY templates ./templates
COPY static ./static

RUN cargo build --release --locked

# ---- runtime stage --------------------------------------------------------
FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home --shell /usr/sbin/nologin sanchay \
    && mkdir -p /data \
    && chown sanchay:sanchay /data

COPY --from=builder /app/target/release/sanchay /usr/local/bin/sanchay
COPY --from=builder /app/templates ./templates
COPY --from=builder /app/static ./static

WORKDIR /app
USER sanchay

ENV DATABASE_URL=sqlite:///data/sanchay.db \
    BIND_ADDR=0.0.0.0:8080 \
    PLATFORM_FEE_BPS=1000 \
    CHURN_MARGIN_PCT=25 \
    WINBACK_COOLDOWN_DAYS=45 \
    WINBACK_MAX_PER_180_DAYS=2 \
    WINBACK_MAX_PER_RUN=50 \
    SESSION_DAYS=30 \
    COOKIE_SECURE=false \
    FORCE_HTTPS=false \
    PQC_KEY_FILE=/data/pqc.key \
    SEED_ON_EMPTY=true

VOLUME ["/data"]
EXPOSE 8080

CMD ["sanchay"]

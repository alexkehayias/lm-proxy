# Build stage
FROM rust:bookworm AS builder

# aws-lc-sys (the rustls post-quantum crypto provider) is built from C sources
# and needs cmake. The official rust image is based on buildpack-deps, which
# does not include it.
RUN apt-get update && \
    apt-get install -y --no-install-recommends cmake && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /

## Cache rust dependencies
## https://stackoverflow.com/questions/58473606/cache-rust-dependencies-with-docker-build
RUN mkdir ./src && echo 'fn main() { println!("Dummy!"); }' > ./src/main.rs
# Copy the lockfile too so the image builds from the audited dependency set
# (including the rustls/aws-lc-rs versions) rather than resolving fresh.
COPY ./Cargo.toml ./Cargo.lock ./
RUN cargo build --release

## Actually build the app
RUN rm -rf ./src
COPY ./src ./src
RUN touch -a -m ./src/main.rs
RUN cargo build --release

# Run stage
FROM debian:bookworm-slim AS runner

# TLS is handled in-process by rustls + aws-lc-rs (statically linked), so no
# libssl is needed at runtime. ca-certificates provides the system trust store
# that rustls-platform-verifier reads.
RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates && \
    rm -rf /var/lib/apt/lists/*

ARG HOST=0.0.0.0
ARG PORT=4000
# Multiple upstreams: space-separated "name=url" pairs
# Example: --build-arg UPSTREAM="openai=https://api.openai.com/v1 anthropic=https://api.anthropic.com/v1"
ARG UPSTREAM
ARG METRICS_URL
# Must accompany METRICS_URL. Prefer setting it at runtime (docker run -e
# METRICS_SECRET=...) so the value isn't baked into the image; the build arg
# mirrors the other config knobs.
ARG METRICS_SECRET
# Claude Code auto-mode classifier. CLASSIFIER_API_KEY is a secret; prefer
# setting it at runtime (docker run -e CLASSIFIER_API_KEY=...) over a build arg.
ARG CLASSIFIER_MODEL
ARG CLASSIFIER_UPSTREAM
ARG CLASSIFIER_API_KEY
ARG CLASSIFIER_PROTOCOL
ARG CLASSIFIER_TIMEOUT_SECS
ENV HOST=${HOST} PORT=${PORT} UPSTREAM=${UPSTREAM} METRICS_URL=${METRICS_URL} METRICS_SECRET=${METRICS_SECRET} \
    CLASSIFIER_MODEL=${CLASSIFIER_MODEL} CLASSIFIER_UPSTREAM=${CLASSIFIER_UPSTREAM} \
    CLASSIFIER_API_KEY=${CLASSIFIER_API_KEY} CLASSIFIER_PROTOCOL=${CLASSIFIER_PROTOCOL} \
    CLASSIFIER_TIMEOUT_SECS=${CLASSIFIER_TIMEOUT_SECS}
COPY entrypoint.sh /entrypoint.sh
RUN ["chmod", "+x", "/entrypoint.sh"]

ARG USER=appuser
RUN addgroup --system $USER && adduser --system --ingroup $USER $USER

# Use the compiled binary rather than cargo
COPY --from=builder /target/release/lm-proxy /lm-proxy

USER $USER

ENV RUST_LOG=info

EXPOSE 4000

ENTRYPOINT ["./entrypoint.sh"]
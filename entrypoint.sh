#!/bin/sh
# Optional sanity checks – remove if you don't need them.
: "${HOST:?HOST not set}"
: "${PORT:?PORT not set}"

# Build args array
set -- --host "$HOST" --port "$PORT"

# UPSTREAM can be a single value or space-separated list for multiple upstreams
# Example: UPSTREAM="openai=https://api.openai.com/v1 anthropic=https://api.anthropic.com/v1"
if [ -n "$UPSTREAM" ]; then
    for upstream in $UPSTREAM; do
        set -- "$@" --upstream "$upstream"
    done
fi

# Optional metrics posting. Posts are signed with HMAC-SHA256, so the shared
# secret must accompany the URL.
if [ -n "${METRICS_URL:-}" ]; then
    : "${METRICS_SECRET:?METRICS_SECRET not set}"
    set -- "$@" --metrics-url "$METRICS_URL" --metrics-secret "$METRICS_SECRET"
fi

# Optional Claude Code auto-mode classifier.
if [ -n "${CLASSIFIER_MODEL:-}" ]; then
    set -- "$@" --classifier-model "$CLASSIFIER_MODEL"
    if [ -n "${CLASSIFIER_UPSTREAM:-}" ]; then
        set -- "$@" --classifier-upstream "$CLASSIFIER_UPSTREAM"
    fi
    if [ -n "${CLASSIFIER_API_KEY:-}" ]; then
        set -- "$@" --classifier-api-key "$CLASSIFIER_API_KEY"
    fi
    if [ -n "${CLASSIFIER_PROTOCOL:-}" ]; then
        set -- "$@" --classifier-protocol "$CLASSIFIER_PROTOCOL"
    fi
    if [ -n "${CLASSIFIER_TIMEOUT_SECS:-}" ]; then
        set -- "$@" --classifier-timeout-secs "$CLASSIFIER_TIMEOUT_SECS"
    fi
fi

exec /lm-proxy "$@"

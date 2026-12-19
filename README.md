# lm-proxy

An HTTP proxy server that sits between clients and OpenAI and Anthropic API conforming endpoints to provide request forwarding with usage monitoring capabilities.

## Features

- **Request Proxying**: Forwards any HTTP request (GET, POST, PUT, DELETE, etc.) to an upstream API
- **Usage Tracking**: Automatically monitors and logs normalized usage statistics (input, output, cache read, cache write) from:
  - OpenAI chat completion endpoints
  - OpenAI completion endpoints
  - OpenAI embedding endpoints
  - Anthropic `/v1/messages` API (both streaming and non-streaming)
- **Metrics Posting**: Optionally posts signed token counts to a webhook endpoint for aggregation
- **Streaming Support**: Handles both streaming (SSE) and non-streaming responses correctly
- **Header Filtering**: Automatically filters out hop-by-hop headers that shouldn't be forwarded
- **Preserves Metadata**: Maintains HTTP methods, query parameters, and custom headers during proxying
- **Claude Code Auto Mode**: Answers Claude Code's server-side `safeguards` checks with a configurable classifier model on a configurable upstream

## Installation

### Prerequisites

- Rust 1.91.1 or later
- Cargo (comes with Rust)

### Building

```bash
cargo build --release
```

## Configuration

The proxy can be configured via command-line arguments:

### Arguments

| Flag               | Default                     | Description                                                      |
|--------------------|-----------------------------|------------------------------------------------------------------|
| `--upstream`       | `https://api.openai.com/v1` | Repeatable: `name=url` or bare URL. See examples below.          |
| `--host`           | `0.0.0.0`                   | The host address the proxy should listen on                      |
| `--port`           | `3000`                      | The port the proxy should listen on                              |
| `--metrics-url`    | (none)                      | Optional URL to post usage metrics to                            |
| `--metrics-secret` | (none)                      | Shared secret used to sign metrics posts. Required with `--metrics-url` |
| `--classifier-model` | (none) | Model that answers Claude Code auto-mode safety checks. Enables auto mode support. |
| `--classifier-upstream` | default upstream | Name of a configured `--upstream` or a base URL (e.g. `https://api.openai.com/v1`) for the classifier call |
| `--classifier-api-key` | (none) | API key for the classifier upstream. When omitted the incoming request's `Authorization`/`x-api-key` headers are reused |
| `--classifier-protocol` | `openai` | Classifier wire protocol: `openai` (`POST {base}/chat/completions`) or `anthropic` (`POST {base}/messages`) |
| `--classifier-timeout-secs` | `30` | Maximum seconds to wait for the classifier before marking tool calls unavailable |

When running the Docker image, `METRICS_URL` and `METRICS_SECRET` are read from
the environment (or passed as build args, like `UPSTREAM`). Setting
`METRICS_URL` without `METRICS_SECRET` is a startup error. Prefer supplying the
secret at runtime so it isn't baked into the image.

The auto-mode classifier is configured the same way through `CLASSIFIER_MODEL`,
`CLASSIFIER_UPSTREAM`, `CLASSIFIER_API_KEY`, `CLASSIFIER_PROTOCOL` and
`CLASSIFIER_TIMEOUT_SECS`. `CLASSIFIER_API_KEY` is a secret: prefer passing it
at runtime (`docker run -e CLASSIFIER_API_KEY=...`) rather than baking it into
the image.

### Multi-Upstream Routing

When multiple `--upstream` values are configured, the proxy routes requests based on the first path segment:

```bash
# Configure two upstreams
cargo run -- \
  --upstream openai=https://api.openai.com/v1 \
  --upstream anthropic=https://api.anthropic.com/v1
```

Requests are then routed as follows:

```
POST /openai/chat/completions     →  https://api.openai.com/v1/chat/completions
POST /anthropic/v1/messages       →  https://api.anthropic.com/v1/messages
```

If no upstream name prefix matches, the proxy falls back to an upstream named `"default"`, or the single configured upstream if there is exactly one.

## Claude Code Auto Mode

Claude Code's auto mode uses a server-side safety classifier. From v2.1.278
onwards a session in auto mode sends a `safeguards` array on every
`POST /v1/messages` and expects a `safeguard_results` array back with a verdict
for each `tool_use` block in the response. Anthropic's own API (and Claude on
Bedrock InvokeModel, Vertex AI and Bedrock Mantle) answers that check itself.

When the proxy routes `/v1/messages` to a model that cannot answer the check,
configure a classifier and the proxy will ask it for the verdicts:

```bash
cargo run -- \
  --upstream anthropic=https://api.anthropic.com/v1 \
  --upstream openai=https://api.openai.com/v1 \
  --classifier-model gpt-5-mini \
  --classifier-upstream openai \
  --classifier-api-key "$OPENAI_API_KEY"
```

With that configuration:

1. A request carrying `safeguards` is detected. For backends that do not
   understand the field, it is removed before forwarding so they will not
   reject the request. Known native providers (Anthropic, Bedrock, Vertex) keep
   the field and answer the check themselves.
2. Once the upstream response arrives, every `tool_use` block is sent to the
   classifier together with the agent's environment (`classifier_context`) and
   the conversation so far.
3. The classifier's verdicts are stamped into the response as
   `safeguard_results`, either on the JSON response (non-streaming) or inside
   the `delta` of the final `message_delta` event (streaming). Claude Code then
   blocks flagged calls and runs the rest without its own paid classifier
   requests.

A response that already contains `safeguard_results` is left untouched, so
routing to a provider that answers the check natively still works.

### Classifier configuration

- **`--classifier-upstream`** is either the name of one of the `--upstream`
  entries or a base URL. A named upstream's URL is used as the base, just as
  it is for forwarded requests. A `/v1` version segment is added when the base
  does not already end with one (so both `http://host:1234` and
  `https://api.openai.com/v1` work). When omitted, the `"default"` upstream
  (or the only upstream) is used.
- **`--classifier-protocol openai`** (the default) posts to
  `{base}/v1/chat/completions` (or `{base}/chat/completions` when the base
  already ends with `/v1`) and reads `choices[0].message.content`.
- **`--classifier-protocol anthropic`** posts to `{base}/v1/messages` (or
  `{base}/messages` when the base already ends with `/v1`) and reads the text
  blocks of `content`.
- **`--classifier-api-key`** is optional. Without it, the incoming request's
  `Authorization`, `x-api-key` and `anthropic-version` headers are reused for
  the classifier call only when the classifier upstream has the same origin
  (scheme, host, and port) as the request's upstream; otherwise the classifier
  call is sent without client credentials. Set `--classifier-api-key` when the
  classifier lives on a different host.
- **`--classifier-timeout-secs`** defaults to 30. If the classifier does not
  answer in time, every tool call is marked `unavailable` with reason
  `timeout`; other failures use `error`, `refused`, `input_too_long` or
  `truncated`. An `unavailable` verdict still counts as a server review, so
  auto mode stays enabled.

The classifier sees the conversation, tool results, and tool-call inputs
(clipped to keep the call small), so point it at a deployment you trust with
the same data as the coding model. Pick a fast, cheap model that reliably
returns JSON — the classifier runs on every turn that ends in a tool call.

## Running behind Nginx

If you run a reverse proxy in front of `lm-proxy`:
- Set the `max_body_size` to `10m` or higher (default is `1m`) depending on expected usage
- Set `proxy_buffering` to `off` to avoid malformed SSE events

### Examples

```bash
# Proxy requests to OpenAI's API (default)
cargo run

# Proxy requests to a custom upstream server
cargo run -- --upstream http://localhost:8080/api --host localhost --port 3000

# With metrics posting to a signed webhook endpoint
cargo run -- --metrics-url https://<webhook-proxy-url>/lm-proxy --metrics-secret "$WEBHOOK_SECRET"

# Multiple upstreams (path-based routing)
cargo run -- \
  --upstream openai=https://api.openai.com/v1 \
  --upstream anthropic=https://api.anthropic.com/v1 \
  --upstream ollama=http://localhost:11434/v1
```

## Usage

### Starting the Server

```bash
cargo run
```

The server will start listening on the configured address (default: `http://0.0.0.0:3000`).

### Making Requests

All requests to the proxy are forwarded to the upstream API, preserving the path.

With a single upstream (backward compatible), the path is forwarded as-is:

```bash
# Proxy a chat completion request (with usage tracking)
curl -X POST http://localhost:3000/v1/chat/completions \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer YOUR_API_KEY" \
  -d '{
    "model": "gpt-4",
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

With multiple upstreams, prefix the path with the upstream name:

```bash
# Route to the "openai" upstream
curl -X POST http://localhost:3000/openai/v1/chat/completions \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer YOUR_API_KEY" \
  -d '{
    "model": "gpt-4",
    "messages": [{"role": "user", "content": "Hello!"}]
  }'

# Route to the "anthropic" upstream
curl -X POST http://localhost:3000/anthropic/v1/messages \
  -H "Content-Type: application/json" \
  -H "x-api-key: YOUR_ANTHROPIC_KEY" \
  -d '{
    "model": "claude-sonnet-4-6",
    "max_tokens": 1024,
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

### Usage Tracking

Usage statistics are automatically logged for tracked endpoints (completions, embeddings, Anthropic messages). The proxy normalizes both OpenAI and Anthropic usage into a common four-bucket shape:

| Bucket       | OpenAI source                                              | Anthropic source                       |
|--------------|------------------------------------------------------------|----------------------------------------|
| `input`      | `prompt_tokens - cached_tokens` (fresh, non-cached input) | `input_tokens`                         |
| `output`     | `completion_tokens` (includes reasoning tokens)            | `output_tokens`                        |
| `cache_read`  | `prompt_tokens_details.cached_tokens`                      | `cache_read_input_tokens`              |
| `cache_write` | always 0 (OpenAI auto-caches; writes aren't billed)       | `cache_creation_input_tokens`          |
| `reasoning`   | `completion_tokens_details.reasoning_tokens` (optional)    | `output_tokens_details.thinking_tokens` (optional) |

Each bucket is billed at a different rate, so preserving all four lets downstream cost estimators apply provider-specific pricing. The log format is:

```
[USAGE] input=10 output=42 cache_read=5 cache_write=0 reasoning=None
```

#### Metrics Posting

When `--metrics-url` is configured, the proxy POSTs a JSON payload to the specified endpoint after each request. The payload carries all four buckets (plus optional `reasoning`):

```json
{
  "input": 10,
  "output": 42,
  "cache_read": 5,
  "cache_write": 0,
  "reasoning": null
}
```

Metrics are posted asynchronously (fire-and-forget) to avoid impacting request latency.

Every post is signed with HMAC-SHA256 so the receiving proxy can authenticate it before accepting it:

- `X-Webhook-Timestamp: <unix seconds>`
- `X-Webhook-Signature: sha256=<hex HMAC-SHA256 of "<timestamp>.<raw body>">`

The HMAC key is `--metrics-secret` and must match the shared secret configured on the receiving proxy. The body is serialized once and those exact bytes are both signed and sent. Receivers typically reject timestamps more than ±5 minutes from now, so the proxy host's clock must be reasonably accurate (NTP).

#### Streaming Caveat: Per-Chunk Double-Counting

For **streaming** responses, the proxy parses usage from each SSE chunk independently and fires a metrics POST for every chunk that contains a `usage` field. This is simple but introduces two caveats specific to Anthropic streams:

1. **Two events per request.** Anthropic emits usage on `message_start` (carrying `input_tokens`) and again on the final `message_delta` (carrying cumulative `output_tokens`). Downstream sees ~2 metrics events per Anthropic stream, not 1.

2. **Small overcount on `output`.** The final `message_delta`'s `output_tokens` is *cumulative* for the whole response (it already includes the placeholder `1` from `message_start`). Summing both events' `output` overcounts by ~1 token (bounded, sub-percent error on typical responses).

OpenAI streams do not have this issue — usage is emitted only on the final chunk.

Non-streaming responses are unaffected: a single metrics event is posted per request with the complete `Usage`.

If accurate per-request accounting matters more to you than simplicity, a future change could accumulate across chunks and post one event when the stream ends. For now, downstream consumers should treat Anthropic streaming events as **additive across `input`** (only one event carries input) but **non-additive across `output`** (the final `message_delta` is authoritative; earlier values are placeholders).

## Development

### Running Tests

```bash
# Run all tests (including integration tests)
cargo test

# Run only unit tests
cargo test --lib

# Run only end-to-end tests
cargo test --test e2e_test

# Run tests with output
cargo test -- --nocapture
```

### Code Quality

```bash
# Run Clippy for linting
cargo clippy

# Check code without building
cargo check
```

## Architecture

The proxy server follows a simple request forwarding architecture:

1. **Request Reception**: Axum HTTP server receives incoming requests
2. **Processing**:
   - Extracts method, URI, headers, and body from the request
   - Filters out hop-by-hop headers (connection, keep-alive, transfer-encoding, etc.)
   - Constructs the upstream URL by combining the configured upstream URL with the request path
3. **Forwarding**: Uses reqwest HTTP client to forward the request to upstream
4. **Response Handling**:
   - For non-streaming responses: Tracks usage from response body if applicable
   - For streaming responses (text/event-stream): Parses usage data on-the-fly from SSE chunks and logs it
   - Returns the upstream response (status, headers, body) to the client

### Hop-by-hop Header Filtering

The proxy automatically filters out hop-by-hop headers that should not be forwarded according to HTTP specifications:

- `connection`
- `keep-alive`
- `proxy-authenticate`
- `proxy-authorization`
- `te`
- `trailers`
- `transfer-encoding`
- `upgrade`

## Example Output

When serving requests with usage tracking:

```
[INFO] Starting lm-proxy...
[INFO] Upstream configured: name=openai url=https://api.openai.com/v1
[INFO] Upstream configured: name=anthropic url=https://api.anthropic.com/v1
[INFO] Listening on 0.0.0.0:3000
[USAGE] input=10 output=42 cache_read=5 cache_write=0 reasoning=None
```

# HTTP API

`inferenced` exposes three groups of routes:

1. **OpenAI-compatible (`/v1/*`)** — transparently proxied to `mlx_lm.server`.
2. **Admin (`/admin/*`)** — model management; intended for use by an operator like [`inferenced-operator`](https://github.com/dormlab/inferenced-operator).
3. **Operational (`/healthz`, `/metrics`, `/`)** — for monitoring / liveness.

All routes are subject to the source-CIDR allow-list (default
Tailscale + loopback). The bridge does not implement OpenAI-style
`Authorization: Bearer` token validation in v0.1; the v0.2 admin-API
work will add that for the `/admin/*` routes specifically.

## OpenAI surface

Anything `mlx_lm.server` accepts, `inferenced` forwards verbatim. The
fallback handler streams the response body straight back, so SSE-based
chat completions stream through the bridge without buffering.

```text
GET  /v1/models                  → list of currently-loaded models
POST /v1/chat/completions        → chat (supports stream=true)
POST /v1/completions             → legacy text completions
```

Example (non-streaming):

```sh
curl -s http://localhost:11434/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{
    "model": "mlx-community/Qwen2.5-3B-Instruct-4bit",
    "messages": [{"role":"user","content":"hello"}],
    "stream": false,
    "max_tokens": 100
  }' | jq .choices[0].message.content
```

Streaming:

```sh
curl -N http://localhost:11434/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{ ..., "stream": true }'
```

## Admin API

All admin routes return JSON with `Content-Type: application/json` on
success.

### `GET /admin/info`

Live host capabilities + currently loaded model.

```json
{
  "hostname": "amelia",
  "memory_total_bytes": 17179869184,
  "memory_free_bytes":  4429185024,
  "cpu_brand": "Apple M4",
  "cpu_cores": 10,
  "current_model": "mlx-community/Qwen2.5-3B-Instruct-4bit",
  "version": "0.1.0",
  "timestamp": 1761617655
}
```

### `GET /admin/models`

List of currently-loaded models. v0.1 always returns 0 or 1 entries
(single-model supervisor); v0.2 will return many.

```json
[ { "id": "mlx-community/Qwen2.5-3B-Instruct-4bit", "backend_port": 18080 } ]
```

### `POST /admin/models`

Body: `{ "id": "<huggingface-id>" }`. Swaps the running model for the
given one — kills the existing `mlx_lm.server` child, spawns a new one
with the new id, and updates `current_model`.

Returns the same `ModelEntry` shape as `GET /admin/models`.

```sh
curl -X POST http://localhost:11434/admin/models \
  -H 'Content-Type: application/json' \
  -d '{"id": "mlx-community/Qwen2.5-7B-Instruct-4bit"}'
```

### `DELETE /admin/models/{id}`

Unloads the named model. The supervisor enters an idle state; further
`/v1/*` requests will 502 until a `POST /admin/models` re-loads
something. Returns `204 No Content` on success, `404` if the named id
isn't currently loaded.

## Operational

### `GET /healthz`

`200 ok` if `inferenced` itself is alive AND its supervised
`mlx_lm.server` answers `/v1/models`. `503` otherwise.

### `GET /metrics`

Prometheus exposition. See [metrics.md](./metrics.md).

### `GET /`

Trivial HTML landing page with links to the routes above.

## Errors

| Code | When | Body |
|---|---|---|
| `403` | Source IP not in `--allow-cidrs` | `source not allowed\n` |
| `404` | Path doesn't match `/v1/*`, `/admin/*`, etc., or trying to delete an unloaded model | `not found\n` or `loaded model is "X", not "Y"\n` |
| `502` | Upstream `mlx_lm.server` returned a network error | `upstream error: ...\n` |
| `500` | Local error encoding metrics, parsing host info, etc. | `error: ...\n` or `encode failure\n` |

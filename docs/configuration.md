# Configuration

Every option is settable via a CLI flag *or* an environment variable. Env
vars are usually preferable in a `launchd` plist or container. Required
values have no default; everything else has a sane one for a single
Apple Silicon Mac.

## Reference

| Flag | Env var | Default | Description |
|---|---|---|---|
| `--bind` | `INFERENCED_BIND` | `0.0.0.0:11434` | Public listen address. Bind to `127.0.0.1:11434` for local-only; use `0.0.0.0:11434` plus a CIDR allow-list for Tailscale-only access. |
| `--model` | `INFERENCED_MODEL` | `mlx-community/Qwen2.5-3B-Instruct-4bit` | HuggingFace model ID passed straight to `mlx_lm.server --model`. Loaded lazily on first inference request. |
| `--mlx-lm-server` | `INFERENCED_MLX_LM_SERVER` | `/opt/homebrew/bin/mlx_lm.server` | Absolute path to the supervised executable. Use `which mlx_lm.server` to find yours; user `pip install --user` typically puts it at `~/Library/Python/3.12/bin/mlx_lm.server`. |
| `--backend-port` | `INFERENCED_BACKEND_PORT` | `18080` | Loopback port the supervised `mlx_lm.server` binds to. Internal only — never exposed. Change if `18080` collides with something else on your host. |
| `--allow-cidrs` | `INFERENCED_ALLOW_CIDRS` | `100.64.0.0/10,fd7a:115c:a1e0::/48,127.0.0.0/8,::1/128` | Comma-separated allow-list. Everything outside these prefixes gets a `403 source not allowed`. Use `0.0.0.0/0,::/0` to disable. |

## Logging

`inferenced` uses [`tracing`](https://docs.rs/tracing) with the standard
`RUST_LOG`-style env filter:

```sh
RUST_LOG=inferenced=debug,tower_http=info ./inferenced
```

Default filter: `inferenced=info,tower_http=warn`.

`mlx_lm.server`'s stdout/stderr is captured and re-emitted as `tracing`
events with target `mlx_lm.server` — its `info` lines come through at
`debug` and stderr at `warn`. Crank to `RUST_LOG=mlx_lm.server=info` to
see Python prints.

## Recommended settings by deployment

### Solo developer on a workstation

```sh
inferenced \
  --bind 127.0.0.1:11434 \
  --allow-cidrs 0.0.0.0/0,::/0 \
  --model mlx-community/Qwen2.5-3B-Instruct-4bit
```

Local-only, no auth needed.

### Tailscale-only (default; recommended for shared hosts)

```sh
inferenced \
  --bind 0.0.0.0:11434 \
  --model mlx-community/Qwen2.5-7B-Instruct-4bit
```

Default `--allow-cidrs` covers Tailscale + loopback. Anything outside the
tailnet gets 403.

### Behind a reverse proxy / Cloudflare Tunnel

Bind the daemon to localhost, let the proxy handle network ACLs, and
disable our filter:

```sh
inferenced \
  --bind 127.0.0.1:11434 \
  --allow-cidrs 127.0.0.0/8,::1/128
```

## Choosing a model

Anything compatible with `mlx_lm.server --model` works. For Apple Silicon
hosts in the 16–24 GB RAM range, the
[`mlx-community`](https://huggingface.co/mlx-community) namespace is
where the curated quantized models live:

| Model | Memory | Speed (M4, our bench) | Notes |
|---|---|---|---|
| `mlx-community/Qwen2.5-1.5B-Instruct-4bit` | ~1.0 GB | ~50 tok/sec | Snappy, fine for tools/agents |
| `mlx-community/Qwen2.5-3B-Instruct-4bit` | ~1.9 GB | ~22 tok/sec | Sweet spot for chat |
| `mlx-community/Qwen2.5-7B-Instruct-4bit` | ~4.5 GB | ~10 tok/sec | More capable; usable |
| `mlx-community/Qwen2.5-14B-Instruct-4bit` | ~8.5 GB | ~3-5 tok/sec | Slow, fits 16 GB tightly |

Larger models work, but 32 GB RAM is much more comfortable.

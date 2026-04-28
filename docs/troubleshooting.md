# Troubleshooting

## `Connection refused` from clients

The daemon isn't listening yet, or it's bound to the wrong address.

```sh
# Confirm the daemon is up:
sudo launchctl print system/dev.dormlab.inferenced | head -10

# Confirm the listening port:
lsof -i :11434
```

If the daemon is up but bound to `127.0.0.1`, change `--bind` (or
`INFERENCED_BIND`) to `0.0.0.0:11434`.

## `403 source not allowed`

You're connecting from outside the configured `--allow-cidrs`. Defaults
are Tailscale + loopback. Either:

- Connect via Tailscale, or
- Add your client's CIDR: `--allow-cidrs 100.64.0.0/10,fd7a:115c:a1e0::/48,127.0.0.0/8,::1/128,192.168.1.0/24`.

## First request hangs for ~30 seconds

That's the model download (~2 GB for Qwen2.5-3B-4bit). Watch progress in
the logs:

```sh
tail -f /var/log/inferenced.log
```

Subsequent requests are fast (load time after restart is ~5–10 seconds
since macOS keeps the file cached).

## Tokens-per-second is slow

A few possibilities:

1. **Wrong backend.** The daemon supervises Python's `mlx_lm.server`, which
   uses Metal automatically on Apple Silicon. Make sure the model id is an
   `mlx-community/*-4bit` (or `*-8bit`) variant — not the unquantized
   FP16 weights, which fall back to CPU on consumer SoCs.
2. **Display awake.** Heavy GPU use while a display is rendering shares
   the SoC. Headless setup with display sleep helps.
3. **Other things using the GPU.** Aerial wallpapers, video calls, etc.
4. **Huge context.** Long prompts make prefill expensive. Trim
   conversations or set lower `max_tokens` for time-sensitive use cases.

Bench the raw library to confirm:

```sh
mlx_lm.generate \
  --model mlx-community/Qwen2.5-3B-Instruct-4bit \
  --prompt "hello" \
  --max-tokens 200
```

If `mlx_lm.generate` is fast but the daemon is slow, it's the proxy
layer — open an issue with reproducer.

## `pyexpat ImportError` when installing `mlx-lm`

`brew upgrade python@3.12` left a Python install whose cached
`pyexpat.cpython-3xx-darwin.so` is linked against an older `libexpat`.
Fix:

```sh
brew reinstall python@3.12
python3.12 -m pip install --user --break-system-packages --force-reinstall mlx-lm
```

## `mlx_lm.server: command not found`

The pip-installed scripts go into a directory that isn't on `root`'s
default PATH. Use the absolute path:

```sh
which mlx_lm.server
# /Users/you/Library/Python/3.12/bin/mlx_lm.server

inferenced --mlx-lm-server /Users/you/Library/Python/3.12/bin/mlx_lm.server
```

## The supervisor restart-loops `mlx_lm.server`

Symptom: `mlx_lm.server respawned` lines every few seconds in the logs.

Run `mlx_lm.server` manually with the same args to see the actual error:

```sh
mlx_lm.server --model mlx-community/Qwen2.5-3B-Instruct-4bit --host 127.0.0.1 --port 18080
```

Common: out of disk for the model cache, or out of RAM trying to load a
model bigger than the host can fit.

## Health check shows `backend status 503`

The daemon is up but `mlx_lm.server` isn't ready. This is normal during
the first ~30 seconds after start (model download/load). Persistent 503s
mean the supervisor is restart-looping — see above.

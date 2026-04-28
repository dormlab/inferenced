# Changelog

## [Unreleased]

## [0.1.0] - initial release

### Added
- Single-model supervisor wrapping `mlx_lm.server` with restart-on-crash and graceful shutdown.
- OpenAI-compatible `/v1/*` proxy preserving SSE streaming.
- Source-CIDR allow-list (defaults to Tailscale + loopback).
- Admin API: `GET /admin/info`, `GET /admin/models`, `POST /admin/models`, `DELETE /admin/models/{id}`.
- Prometheus `/metrics` with `inferenced_requests_total{route,status}`.
- `/healthz` upstream-aware liveness check.
- `launchd` LaunchDaemon plist template.
- `tracing` structured logging.

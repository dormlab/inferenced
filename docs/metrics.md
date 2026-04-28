# Metrics

`inferenced` exposes Prometheus metrics at `GET /metrics` (text exposition
format `0.0.4`). Every running daemon emits its own `/metrics`; aggregate
across the fleet by configuring Prometheus to scrape each `inferenced`
endpoint.

## Reference

| Name | Type | Labels | Description |
|---|---|---|---|
| `inferenced_requests_total` | counter | `route`, `status` | Total HTTP requests served. `route` is currently `proxy` (anything reaching the OpenAI fallback handler); `status` is `2xx`/`3xx`/`4xx`/`5xx`/`denied`. |

`denied` is requests rejected by the source-CIDR filter. Useful for
catching misconfigured clients.

## Prometheus scrape config

```yaml
scrape_configs:
  - job_name: inferenced
    scrape_interval: 15s
    static_configs:
      - targets:
          - 100.102.119.75:11434  # amelia
          - 100.64.169.42:11434   # derek
          - 100.77.36.51:11434    # lexie
        labels:
          source: mac-mini
    relabel_configs:
      - source_labels: [__address__]
        regex: '100\.102\.119\.75:.*'
        target_label: instance
        replacement: amelia
      - source_labels: [__address__]
        regex: '100\.64\.169\.42:.*'
        target_label: instance
        replacement: derek
      - source_labels: [__address__]
        regex: '100\.77\.36\.51:.*'
        target_label: instance
        replacement: lexie
```

## Useful queries

```promql
# Per-host RPS by status class
sum by (instance, status) (rate(inferenced_requests_total[1m]))

# Cluster-wide error rate (%)
100 * sum(rate(inferenced_requests_total{status="5xx"}[5m]))
    / sum(rate(inferenced_requests_total[5m]))

# Denied requests = misconfigured client or attempted intrusion
rate(inferenced_requests_total{status="denied"}[5m])
```

## Roadmap

`inferenced_*` is intentionally tiny in v0.1. Planned additions in v0.2:

- `inferenced_inference_duration_seconds_bucket` — histogram of
  end-to-end request latency.
- `inferenced_tokens_generated_total` — counter scraped from `mlx_lm.server`'s
  output to track tokens-per-second across the fleet.
- `inferenced_model_loaded_seconds` — gauge: epoch when the current model
  finished loading. Useful for knowing whether you're hitting cold-start
  latency.
- `inferenced_supervisor_restarts_total` — counter for `mlx_lm.server`
  respawns.

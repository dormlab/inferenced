# Contributing

Thanks for your interest! `inferenced` is a small project; PRs are
welcome but please open an issue first for larger changes so we can
agree on direction.

## Quick start for contributors

```sh
git clone https://github.com/dormlab/inferenced
cd inferenced
cargo test                      # unit tests
cargo run -- --help             # see all CLI options
```

See [`docs/development.md`](./docs/development.md) for the full layout
and conventions.

## Pull request checklist

- [ ] `cargo fmt` clean.
- [ ] `cargo clippy --all-targets -- -D warnings` clean.
- [ ] `cargo test` passes.
- [ ] If you added a public route, [`docs/api.md`](./docs/api.md) is updated.
- [ ] If you added a config flag, [`docs/configuration.md`](./docs/configuration.md) is updated.
- [ ] If you added a metric, [`docs/metrics.md`](./docs/metrics.md) is updated.
- [ ] [`CHANGELOG.md`](./CHANGELOG.md) has an entry under `[Unreleased]`.

## License

By contributing you agree that your work is licensed under the project's
MIT License.

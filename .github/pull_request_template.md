## Summary

<!-- What changes and why. Link the issue / ADR. -->

## Component(s)

- [ ] nc-agent / runtime
- [ ] nc-control-plane
- [ ] transport / identity
- [ ] scheduler / migration / checkpoint
- [ ] desktop
- [ ] native / python
- [ ] docs only

## Verification

<!-- Commands run and their results. Paste real output; do not claim results that were not observed. -->

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] Frontend: `npm run -w apps/desktop typecheck && npm run -w apps/desktop build`
- [ ] Benchmarks re-run if a hot path changed (attach p50/p95/p99)

## Safety checklist

- [ ] No new path lets a remote participant reach host files, devices or OS control
- [ ] Thermal / power safeguards are unchanged or strengthened
- [ ] Wire/schema changes are backward compatible or versioned (proto package, SQL migration)
- [ ] Capabilities / limitations doc updated (`docs/capabilities.md`)

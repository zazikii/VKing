## Summary

<!-- Briefly describe what this PR changes and why. -->

## Verification Checklist

- [ ] `bash -n setup.sh update.sh scripts/bench.sh scripts/bump-version.sh` passes
- [ ] Workspace version bumped in `Cargo.toml` via `./scripts/bump-version.sh <X.Y.Z>` (if user-facing)
- [ ] `cargo fmt --all -- --check` passes
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes
- [ ] `cargo test --workspace` passes (`test:///default`, no host KVM mutation)
- [ ] No blocking libvirt calls on the GTK UI thread
- [ ] Existing VM XML edits remain surgical (untouched `virt-manager` XML preserved)
- [ ] No GPL-licensed code copied into this MIT-licensed repository

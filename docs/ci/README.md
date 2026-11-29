# CI activation

The GitHub OAuth token used to create this repository has scopes `gist, read:org, repo` but not
`workflow`. GitHub therefore rejects any push that adds `.github/workflows/ci.yml`:

```
refusing to allow an OAuth App to create or update workflow `.github/workflows/ci.yml` without `workflow` scope
```

The workflow is kept byte-for-byte at `docs/ci/ci.yml.pending`. Activate it with a token that has
the `workflow` scope:

```sh
gh auth refresh -s workflow        # interactive; grants the workflow scope
bash scripts/install-ci.sh         # moves the pending file into .github/workflows/
git add .github/workflows/ci.yml
git commit -m "ci: activate workflow"
git push
```

Until then, run the same gates locally:

```sh
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd ..
bash scripts/check-contracts.sh
bash scripts/check-no-stubs.sh
```

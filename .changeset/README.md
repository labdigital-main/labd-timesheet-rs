# Changesets

Describe user-facing changes with `npx changeset` (pick patch/minor/major and
write a line for the changelog). On merge to `main` a "chore: release" PR is
opened; merging that PR bumps the version in `package.json`, `Cargo.toml` and
`Cargo.lock`, updates `CHANGELOG.md`, and builds and publishes the release.

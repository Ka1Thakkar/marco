# Release operations

The release source branch is `main`; betas are built only from `main`. No release job commits version changes: it stamps the workspace, Cargo.lock and Tauri configuration in its checkout, and checks that all versions agree with the intended tag.

## Repository setup

Enable GitHub Actions and allow the release jobs' requested `contents: write`, `id-token: write` and `attestations: write` permissions. Build provenance requires a repository/account plan that supports GitHub artifact attestations. No signing secrets or GitHub environments are required.

Scheduled workflows run from the repository's default branch. Keep the workflow files on that branch; the beta planner explicitly checks out `main` regardless. Manual runs should also use the maintained workflow branch.

The optional repository variable `PAUSE_BETA=true` disables beta runs, including manual runs. Unset it or set it to `false` to resume. No other repository variables are required.

## Beta

`Scheduled beta` runs daily at 03:17 UTC. It skips a commit already used by the latest published beta. Use **Run workflow → force** to rebuild an unchanged commit. A beta starts at the workspace core version, or at the patch after the latest stable when the workspace version is at or behind stable. Tags and all releases, including drafts, reserve version numbers.

Beta and stable share the `marco-release` concurrency group and never cancel a running release. GitHub concurrency can replace an older pending run; this is a serialization guard, not a durable queue.

The build creates a draft, tests and builds the exact SHA on native runners, uploads 12 assets, and writes `SHA256SUMS`. Each download and the manifest receive build provenance. Only a completely successful run publishes the beta as a prerelease with `latest=false`.

## Stable

Run `Promote the latest beta to stable` with an optional `vX.Y.Z-beta.N` tag. Empty input selects the highest published beta version. Drafts cannot be promoted. Stable rebuilds that beta's exact commit at `X.Y.Z`; it does not use the current branch head.

Stable stays a draft. Review the workflow, checksums, provenance and platform installations, replace the release notes, and publish it as the latest release in GitHub Releases. There is no automated promotion or tag-push publication.

## Failures and validation

Failed release builds leave an incomplete draft. A later beta uses another number, which is why the beta plan job needs `contents: write`: GitHub lists drafts only to tokens that can push. To retry a stable version, inspect and remove its failed draft first; if a tag already exists, investigate it before taking any action. The workflow refuses to overwrite a release or existing tag.

`Quality` validates pull requests, pushes to `main` and version-tag pushes on Linux, macOS and Windows. Since release tags point to unstamped source commits, tag validation stamps that tag's version locally before checking the version contract. It never publishes. The quality gate includes format, clippy and workspace tests.

For local release-script checks:

```sh
node --test scripts/release-plan.test.mjs
node scripts/release-version.mjs verify v0.1.0 # use the current workspace version
printf '[]' | node scripts/release-plan.mjs next-beta
actionlint
```

CLI and desktop updates are manual; see [installation](install.md). An updater, signing credentials, package-manager distribution and additional desktop architectures are outside this pipeline.

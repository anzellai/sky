# Keep Dependabot away from the PIV shim

Type: ci

## Goal

Dependabot's GitHub Actions updates must not edit `.github/workflows/piv.yml`. PIV renders that
file and moves its pins itself.

## Facts

- `.github/dependabot.yml` updates every workflow under `/`, grouped into one pull request.
- `piv.yml` pins `actions/checkout` and `actions/upload-artifact`. A new release of either puts
  a `piv.yml` change into Dependabot's pull request.
- `piv validate` fails a `piv.yml` that differs from the render of `piv.toml`, so that pull
  request could never pass.
- Dependabot supports `exclude-paths` per ecosystem.

## Design

1. The github-actions entry gets `exclude-paths: [.github/workflows/piv.yml]`.
2. The 1.1 `anzellai/piv` ignore entries go, because the 1.2 shim calls no `anzellai/piv` action.
3. Dependabot's other action updates pass with no review, because they only move pins to full
   commit SHAs.

## Risks and rollback

- `piv.yml`'s pins move only when the kit moves them in a new contract version.
- Rollback: revert the merge.

## Tests

- The YAML parses, and `updates[0].exclude-paths` is `[".github/workflows/piv.yml"]`.
- `piv/validate` passes on the pull request.

## Done criteria

- `piv/validate` and the repository's required checks are green on the pull request. Proof:
  `gh pr checks <number>`.

## Progress log

- 2026-12-28: written after a fleet design review found the gap.

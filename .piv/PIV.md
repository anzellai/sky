# PIV: Plan, Implement, Validate

This file is the method. It is the same in every repository that uses the kit.
Do not edit it here. Change it in the kit, then sync.

The method is provider neutral. Any person or coding agent can follow it.
Repository rules in `AGENTS.md` add to it. They cannot remove a hard rule.

## Hard rules

These hold in every repository. No local rule can lift them.

1. Never print an environment, a `.env` file or a secret.
2. Never force-push a default branch.
3. Never delete or move a published tag.
4. Never merge a pull request with a red check.
5. Never use an admin bypass to merge.
6. Never run code from a fork or a pull request head on your own machine.
7. Never lower a tier by hand.
8. Never give a reviewer your own opinion of the work.
9. Never add AI attribution, co-author trailers or session links to commits or pull requests,
   unless the repository turns the `no-ai-attribution` check off.
10. Merge only when every check is green and the final review says DONE.
11. Merge with `piv merge`. It runs `piv audit --pr <n>` first and merges only when that finds nothing.

## The loop

Work in loops of three steps. Plan, then implement, then validate.
A loop ends with a merged pull request or a written reason to stop.

### 1. Discover

Collect facts from the live system before you plan.

- Read the layout, the real CI job names, the settings and the API behaviour.
- Record the command that proves each fact.
- A fact with no command is an open item.
- An open item blocks any work that depends on it.
- Discovery is read-only. It changes nothing.
- A risky assumption gets a spike on a scratch repository, not on a real one.

### 2. Tier the change

The tier comes from the changed paths. The runner computes it.

| Tier | What it covers |
| ---- | -------------- |
| R0 | Docs only. A dependency bump by a bot. An exact revert that touches no R2 path. A sync pull request whose managed files equal the released kit output. |
| R1 | A normal change. Anything unknown. A bot pull request that only moves action pins. Agent instruction files such as `AGENTS.md`, `CLAUDE.md` and `.claude/**`. |
| R2 | CI, workflows, permissions, secrets, security checks, auth, data, deployment, `piv.toml`, `.piv/**`, scanner settings, `.gitattributes`, agent hook settings. |

The highest tier of any path wins.
A repository can add paths to R0 or R2 in `piv.toml`. It cannot take a path out of the
built-in R2 list, and its R0 paths do not lower agent instruction files.

### 3. Plan (R1 and R2)

Write the plan in `docs/plans/<date>-<slug>.md`. Start from `templates/plan.md`.
A plan has these sections:

- Goal.
- Discovery facts, each with its command.
- Consumers and blast radius.
- Reversibility and rollout order.
- Threat model (R2 only).
- Spikes (R2 only).
- Pre-mortem: how this fails, and what stops it.
- Trade-offs with cost.
- Slices, each small enough for one pull request or one commit.
- Done criteria. Each one is provable by a command.
- Progress log.

The rules job checks that the plan exists and has these sections.
Point to an existing plan with a line `Plan: docs/plans/<file>.md` in the pull request body.

### 4. Design review (R2)

A reviewer with fresh context reads the plan.
Give the reviewer only three things: the plan, the tier and `prompts/design-review.md`.

The reviewer:

- re-runs at least three discovery commands,
- looks for bypasses, breaks and simpler options,
- checks that each done criterion is provable by a command,
- ends with a verdict block.

Fix what the reviewer finds, then start a new fresh reviewer.
Stop after three rounds and ask the owner.

### 5. Implement test-first

- Write the failing test first.
- Make it pass.
- Break each rule once on purpose, and see its test fail. This proves the test can fail.
- Keep each commit small. Use a Conventional Commits title of 100 characters or fewer, or
  the repository's own `title_max`.

### 6. Final review (R1 and R2)

A reviewer with fresh context checks the work against the done criteria and the CI evidence.
Give the reviewer only the plan, the tier, the pull request and `prompts/final-review.md`.
The verdict is DONE or NOT DONE. Stop after three rounds and ask the owner.

### 7. Turn a mistake into a check

A mistake that can happen again becomes the strongest check that catches it.
Prefer, in this order:

1. a type or structure rule,
2. a CI rule,
3. a test,
4. text in a document.

### 8. Merge

Merge only when every check is green and the final review says DONE.
Read the diff of a bot pull request before you merge it.

## Review records

A review is recorded as a pull request comment. The comment holds one fenced block.

A final review record:

```
piv-review: final
verdict: DONE
tree: <tree hash of the pull request head>
tier: R1
```

A design review record:

```
piv-review: design
verdict: APPROVE
plan: docs/plans/<file>.md
blob: <blob hash of the plan file that was reviewed>
tier: R2
```

Rules for records:

- A final record binds the head tree. Get it with `git rev-parse HEAD^{tree}`.
- A new commit changes the tree. It needs a new final record.
- A design record binds a plan blob. Get it with `git rev-parse HEAD:docs/plans/<file>.md`.
  The blob must exist at the base or in the pull request.
- The record's tier must equal the tier the runner computes.
- Only the owner counts, or an author named in `review.trusted`. An organisation names its
  reviewers there, because a member may be read-only.
- A design record holds while the plan above its `## Progress log` is unchanged. A new
  log line keeps it. Any other edit to the plan needs a new design record.
- An edited comment never counts. Post a new one.
- The latest matching record wins. A later NOT DONE cancels an earlier DONE.
- After you post a record, re-run the `piv / rules` job. Comments do not start it.

## Checks

The `piv / rules` job runs these checks. Each has a passing and a failing fixture in the kit.

| Check | What fails it |
| ----- | ------------- |
| `tier` | Nothing. It computes the tier for the others. A bad `piv.toml` on the base fails the run. |
| `commit-title` | A commit or pull request title that is not Conventional Commits, or is longer than `title_max`, 100 by default. |
| `plan` | An R1 or R2 pull request with no plan, or a plan that lacks a section. |
| `review-record` | An R1 or R2 pull request with no matching final record, or an R2 one with no design record. |
| `managed-files` | `.piv/PIV.md` or the `AGENTS.md` pointer block differs from the kit. |
| `workflow-pin` | A kit pin that is not a full release SHA, or an added action that is not pinned to a full SHA. |
| `tracked-secrets` | An added path that looks like a secrets file and is not in `secrets.allow`. |
| `scan-suppression` | An added inline suppression, such as `gitleaks:allow`. |
| `personal-mail` | An added line with a mail address that is not an example or noreply address. |
| `no-ai-attribution` | An AI co-author trailer, a "generated with" line or a session link in a commit or the pull request text. On by default. |
| `prose` | Opt-in. An em dash, a semicolon or a sentence over 30 words in added Markdown lines. |

The `piv / scan` job runs gitleaks on the commits in the pull request and osv-scanner on
changed lock files. It reports new findings only.

The hard checks are `tier`, `commit-title`, `managed-files`, `workflow-pin`, `review-record`,
`tracked-secrets` and `scan-suppression`. A repository cannot turn them off.

## Settings

Settings live in `piv.toml` at the repository root.
The runner reads them from the base commit, never from the pull request head.
A pull request that changes `piv.toml` is R2. Its new settings apply only after it merges.

```toml
[tier]
r0 = ["examples/**/*.txt"]   # more R0 paths
r2 = ["migrations/**"]       # more R2 paths

[plan]
dir = "docs/plans"

[checks]
off = ["personal-mail"]      # hard checks cannot be listed here
prose = true
title_max = 100              # longest title, 50 to 200

[secrets]
allow = ["examples/**/.env.test"]

[mail]
allow = ["*@my-domain.example"]

[review]
trusted = ["a-reviewer-login"]

[text]
exclude = ["tests/fixtures/**"]
```

## Safety of the runner

- The runner is fetched from the kit at `job.workflow_sha`. It lives outside the workspace.
- The kit SHA must be the commit of a release tag.
- It runs with `python3 -I`, so it imports only the kit.
- It reads the repository with git commands only. It never runs a script from the repository.
- It ignores the repository's own `.gitattributes` and diff drivers.
- It turns rename detection off, so a moved file counts as new lines.
- The workflow has no inputs. A caller cannot relax it.
- The workflow has no job `if:` and no path filter. Both checks always report.

## Start a fresh reviewer

A fresh reviewer has no memory of your session. That is the point.
Give it only the files named in the prompt. Do not paste your chat or your view of the work.

- **Claude Code.** Start a new session with `claude` in a new terminal. Or start a subagent and
  give it only the prompt file and the plan path. Do not fork the current session.
- **Codex.** Start a new `codex` session in a clean clone. Give it the prompt file and the plan.
- **GitHub Copilot.** Open a new chat thread with no history. Attach only the prompt file and
  the plan.
- **Cursor.** Open a new chat with no earlier context. Add the prompt file and the plan.
- **Gemini.** Start a new `gemini` session in a clean clone. Give it the prompt file and the plan.
- **A person.** Send the prompt file, the plan and the tier. Nothing else.

After the review, post its verdict block as a new pull request comment.
Then re-run the `piv / rules` job.

## A repository with no CI

Give it a test job first. Use `prompts/bootstrap.md`.
Adopt the kit only after that job is green on the default branch.

## Limits

- The owner's token is not bound by any of this. An owner can merge a red pull request or edit
  a rule. `piv audit` reports what it can see after the fact.
- A pull request can replace the caller with a fake that reports the same check names.
  GitHub accepts it. `piv merge` runs `piv audit --pr <n>` first and refuses to merge it. A
  merge by any other route skips that check. `piv audit` still reports it afterwards.
- A review record proves that a record was posted. It does not prove who wrote the review.
- Private repositories on a free organisation plan cannot require checks. There they are
  advisory.

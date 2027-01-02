# Contributing to this repository

Issues and pull requests are welcome, most of all a statement that this server answers differently from PostgreSQL 18, with
both answers. (`CONTRIBUTORS.md` is upstream's: it speaks for [malisper/pgrust](https://github.com/malisper/pgrust), not for here.)

An LLM or a coding agent may write a contribution. Say so with a trailer on each commit it wrote, in the model's plain name, and
submit nothing you have not run:

```
Co-Authored-By: <Model Name> <noreply@example.com>
```

## Issues

Use the [issue form](.github/ISSUE_TEMPLATE/issue.md). A security hole goes to a
[private report](https://github.com/Nitjsefnie/pgrust/security/advisories/new), not to the tracker.

Comment `/claim` on an open issue nobody holds to have it assigned to you, and `/unclaim` or `/release` to give it back. How many
you may hold depends on your role; a claim that stands idle for 7 days can be taken over.

## Pull requests

Claim the issue first and name it in the pull request, whose text follows the
[template](.github/PULL_REQUEST_TEMPLATE.md): a check compares the two. One logical change per commit.

`ci gate` runs every check as a leg, and its job `aggregate` says whether all of them passed. On `main` the same workflows run
on their own.

| Leg | What fails it | To run it yourself |
|---|---|---|
| image | the image does not build, start or answer | `docker build -f docker/pgrust/Dockerfile -t pgrust .` |
| tests | a test of the workspace | `cargo test --locked --profile check-test -p <crate>` (needs `libre2-dev` and `libabsl-dev`) |
| rust | a `.rs` file that is new or was formatted before is not formatted; a finding of clippy on a line you add | after a commit `python3 scripts/ci/rust_changed.py fmt origin/main` and `python3 scripts/ci/rust_changed.py clippy origin/main` |
| python | pycodestyle, pylint, an example in a script | `pip install -r requirements-lint.txt`, then the commands of `python-checks.yml` |
| types | more pyright errors than `pyright-baseline.json` records | `pyright` |
| audit | a crate with a published advisory, or a `Cargo.lock` out of step with its manifest | `python3 scripts/ci/rust_changed.py locks`, over every `Cargo.lock` but the workspace's |
| actionlint | a workflow that is malformed or unsafe | `actionlint` and `zizmor .github/workflows/` |
| size | a file over 500 lines that is new or grew | |
| comments | a file over 15 % comments that is new or whose share rose | |
| instructions | a workload that costs 2 % more instructions than its budget | see below |

The recorded numbers (`.github/*.json`, `pyright-baseline.json`) move by themselves on `main` and only in the better direction:
leave them alone in a pull request. `aggregate` is also red when a merge-conflict marker is committed, when `main` has a newer
commit that defines a check (rebase), and when a commit's scope breaks the rule below.

A direct push to `main` starts its checks only once it has landed. `git config core.hooksPath .githooks` makes git run these before
such a push, and refuse it on a finding; pushes to other branches go through unchecked. The hook in git's own folder still runs.

- rustfmt and clippy on the crates it changes
- the size record of each Rust file it changes
- when a `Cargo.toml` or `Cargo.lock` changes: every other `Cargo.lock`, those of `proofs/` included, for being in step
- the tests that read every source for a site without its row or tag: `lint-determinism.sh` and `lint-alloc.sh` of `seams_init`,
  `gravity_lint`, the thread-local census of `session` (`python3 scripts/ci/rust_changed.py scans` runs these alone)

With the same setting a commit that changes a `Cargo.toml` or `Cargo.lock` puts the other lock files in step in the work tree and
is refused until they are added to it.

### The instruction budget

`benchmarks/instructions/budget` holds a few workloads and `budget.json`, what each may cost the released build, counted by
callgrind. The leg `instructions` prints what yours costs. When a change has to cost more, raise the number in `budget.json` to
the printed count and say so on a line of that commit's message:

```
Budget-Raise: <workload> <from> -> <to>
```

`main` takes direct pushes that no budget judges, so a workload can be over before your change: then the same line, with a word
on where the cost came from, is the answer too.

## Commit messages

[Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/): `type(scope)!: summary`.

- The type is one of `build`, `chore`, `ci`, `docs`, `feat`, `fix`, `perf`, `refactor`, `revert`, `style`, `test`.
- The scope is optional and names the subject of the change: a crate (`planner`, `gravity_hosts`), or an area (`docker`, `readme`).
- A workflow's name is a scope for the type `ci` alone: `ci(tests)` changes the workflow `tests`, and `fix(tests)` is refused.
- `!` marks a change that breaks what a user relies on.
- The summary says what is true after the change. The body says why, and gives the counts for a `perf`.

`[skip ci]` in the message keeps a push from starting any workflow.

## Releases

A tag `v*` builds the trained image, pushes it to ghcr.io and then makes a GitHub release with the binaries, their checksums and an
attestation of where they were built. The text of an annotated tag is the release's text.

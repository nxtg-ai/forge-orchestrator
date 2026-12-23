# Contributing to forge-orchestrator

We welcome contributions, from first-time contributors, from people new to Rust, and from people working with AI coding agents.

## Your first PR

1. **Set up.** Install Rust (stable) with [rustup](https://rustup.rs), then:
   ```bash
   git clone https://github.com/nxtg-ai/forge-orchestrator
   cd forge-orchestrator
   cargo build
   ```
2. **Run the tests.** All must pass before you open a PR:
   ```bash
   cargo test --locked
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   ```
3. **Pick an issue.** Issues labelled [`good first issue`](https://github.com/nxtg-ai/forge-orchestrator/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22) are each scoped to one file or area, with acceptance criteria and the command that proves the fix. Comment on the issue to say you are taking it.
4. **Ask.** Questions are welcome in [Discussions](https://github.com/nxtg-ai/forge-orchestrator/discussions) (Q&A), or on the issue itself.
5. **Open the PR** with the template filled in, and with every commit signed off (see the next section).

## Developer Certificate of Origin (DCO)

Every commit must be signed off. Signing off certifies the [Developer Certificate of Origin](https://developercertificate.org): you have the right to submit the change under the project's license.

- Sign off with `git commit -s`. It adds a line such as `Signed-off-by: Your Name <you@example.com>`, using your `user.name` and `user.email`.
- Forgot? Run `git rebase --signoff origin/main`, then push again (with `--force-with-lease` on your own branch).
- **A sign-off means the human contributor certifies the DCO for the whole change, including code an AI agent wrote.**
- The **DCO** check on every pull request fails if any commit lacks a sign-off.

## AI-assisted contributions

**AI-assisted contributions are welcome.** Forge is built with AI agents, and you can use them too.
- A human opens the PR, signs off the commits, and answers the review. You own every line, whoever typed it.
- Say which tools or agents you used in the PR template. Maintainers add the `ai-assisted` label.
- The same tests, CI and review apply. Run the tests yourself before you open the PR.
- One focused change per PR. No bulk or unreviewed PRs: maintainers close PRs that look unread.
- Never paste secrets, tokens or private code into an agent.

## Pull Request Requirements

1. **Tests pass** - `cargo test --locked` must pass with all tests green
2. **Lint clean** - `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` must pass
3. **Conventional commits** - use `feat:`, `fix:`, `docs:`, `chore:` prefixes; the PR title becomes the CHANGELOG line
4. **Signed off** - every commit carries a DCO sign-off (`git commit -s`)

## Counts

`.github/scripts/counts.py` is the one place that counts the MCP tools, the tests and the binary size. Every release carries its output as the asset `counts.json`, written by `release.yml` from the released Linux binary and the test list. Do not commit that file.

If you add an MCP tool, CI names each line in the docs that still states the old number. To check on your machine:

```bash
cargo test --locked -- --list > /tmp/tests.txt
python3 .github/scripts/counts.py --forge target/debug/forge --test-list /tmp/tests.txt --check
```

## Code Style

- Run `cargo fmt` before committing
- No clippy warnings (CI enforces `-D warnings`)
- Stage files explicitly (no `git add -A`)
- Write tests for new functionality

## License

By contributing, you agree that your contributions will be licensed under the project's [Apache License, Version 2.0](LICENSE.md). No separate contributor agreement is needed; the DCO sign-off is all we ask.

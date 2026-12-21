# Contributing to EngiPay

Thanks for helping. EngiPay moves people's money, so this guide is mostly about the few rules that keep it safe. Everything else is ordinary open-source practice.

## Ways to help

- **Pick up an issue.** Issues labelled `good first issue` are small and well scoped. Each one says what done looks like.
- **Report a bug** with the bug report template. Include the network (testnet or mainnet), the wallet, and the steps.
- **Improve the docs.** If something in the README did not work for you, that is a bug in the README.
- **Propose a feature** with the feature request template. Check the scope below first.

Comment on an issue before starting work on it, so two people do not build the same thing. If you have not opened a pull request within a week, the issue goes back to the pool.

## Scope

EngiPay does four things: Naira on and off ramps, scan to pay and receive, wallet to wallet transfers, and funding EngiPay to send or convert. It runs on Stellar, Base and Bitcoin.

Out of scope: lending, staking, yield, trading features, NFTs, and new chains. [PLAN.md](PLAN.md) explains why and is the source of truth.

## Web app contributor guide

Before working on the web app, read [docs/web.md](docs/web.md). It covers the folder structure, the rule that all API calls go through `lib/api.ts`, how to add a new endpoint end to end, how to resolve merge conflicts in shared files without dropping exports, and how to write hook and E2E tests.

## Setting up

### Dev container (recommended)

The fastest way to get a working environment is the dev container in `.devcontainer/`. It pins the Rust and Node toolchains, installs `sqlx-cli` and the Playwright browsers, and starts a Postgres service, so you do not have to install any of them yourself.

- **GitHub Codespaces:** on the repository page, click **Code → Codespaces → Create codespace on main**. The container builds, runs the database migrations, and installs dependencies automatically.
- **Local dev container:** install [Docker](https://docs.docker.com/get-docker/) and the [Dev Containers extension](https://marketplace.visualstudio.com/items?itemName=ms-vscode-remote.remote-containers) for VS Code, then run **Dev Containers: Reopen in Container** from the command palette.

Once the container is ready, the checks in [DEVELOPMENT.md](DEVELOPMENT.md) run inside it:

```bash
# Web app
npm run typecheck
npm test
npm run build

# Backend (Postgres is already running in the container)
cd backend
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The database connection string is provided through the `DATABASE_URL` environment variable. If you need to re-run migrations, use `sqlx migrate run` from `backend/`.

### Web app

Node.js 20.9 or newer.

```bash
npm ci --ignore-scripts
cp .env.example .env.local
npm run dev
```

For Stellar work, install [Freighter](https://www.freighter.app/), switch it to Testnet, and fund an account with [Friendbot](https://lab.stellar.org/account/fund).

### Backend

Docker only. You do not need Rust installed.

```bash
cd backend
cp .env.example .env    # set POSTGRES_PASSWORD
docker compose build toolbox
docker compose run --rm toolbox cargo test
```

#### Database migrations

Migrations live in `backend/migrations/` and use sequential numbering. When adding a new migration:

- **Rebase first**, then take the next free number after the latest migration in `main`.
- **Never edit a merged migration.** Once a migration has landed in `main`, it is permanent. A change needs a new migration with a new number.
- **Check for conflicts** before opening the pull request: if someone else merged a migration while you were working, rebase and renumber yours.

### Git hooks (required)

EngiPay's repository was compromised three times in 2026 through malicious code appended to build config files. The hooks in `scripts/hooks/` run the same checks as CI, locally, before you commit or push.

Enable them with one command:

```bash
git config core.hooksPath scripts/hooks
```

This works on macOS, Linux and **Git Bash on Windows**. The hooks are plain POSIX shell and have no dependencies.

What the hooks do:

| Hook | When | What it blocks |
| --- | --- | --- |
| `pre-commit` | Before every commit | Lines > 1 000 chars in config files; JS obfuscation markers (`global.i =`, `_0x…`) |
| `pre-push` | Before every push | Same checks across all commits in the push |
| `post-merge` | After `git pull` or merge | Warns (does not block) if the merged code contains the same patterns |
| `post-checkout` | After switching branches | Warns if the branch contains the same patterns |

The hooks never run `npm install` or build steps, so they are safe to keep enabled permanently.

## 🌿 Branching & Pull Request Workflow

### Development Branch: `main`
`main` is the only long-lived branch. Fork the repository, branch from `main`, and open your pull request against `main`.

### How to Contribute
1. **Fork and branch**:
   ```bash
   git checkout main
   git pull origin main
   git checkout -b feature/your-feature-name
   ```
2. **Make your changes**: Write atomic commits using [Conventional Commits](https://www.conventionalcommits.org/). Every change MUST include tests.
3. **Run local CI checks** (see [DEVELOPMENT.md](DEVELOPMENT.md)):
   - `npm run typecheck && npm test && npm run build`
   - `cd backend && cargo clippy && cargo test`
4. **Open a Pull Request targeting `main`**:
   - Ensure the base branch is **`main`**.
   - Your PR description MUST contain at least one line linking the issue:
     ```markdown
     closes #<issue number>
     ```
     *(e.g., `Closes #42`)*.
5. **Review**:
   - CI must pass before a maintainer looks at the pull request.
   - A maintainer reviews and merges it. Nothing is merged automatically.

## Before you open a pull request

Run what CI runs. A pull request that fails CI is not reviewed until it passes.

```bash
# Web app
npm run typecheck
npm test
npm run build

# Backend
cd backend
docker compose run --rm toolbox cargo fmt --all
docker compose run --rm toolbox cargo clippy --workspace --all-targets -- -D warnings
docker compose run --rm toolbox cargo test --workspace
```

Keep pull requests small and about one thing. Fill in the template, including how you tested. For anything that sends a transaction, say which testnet transaction you checked it with.

## Pull request scope

- **One issue per pull request.** If you are fixing two unrelated things, open two pull requests.
- **Only touch files the issue names**, unless you discussed a different approach in the issue first. Expanding scope mid-review slows everything down.
- **No drive-by refactors or formatting.** If the code around your change needs improvement, open a separate issue after this one lands.
- **Found something else?** Open a new issue instead of fixing it in this pull request.

These rules keep review fast and low-risk. A pull request that changes things outside its issue will be asked to split or will be closed.

## The rules that matter

### Money

- **Never use floating point for money.** Backend amounts are whole smallest units in `i128` (`engipay_core::Money`). Frontend amounts stay as decimal strings or `bigint` until the moment they are formatted for display.
- **Refuse, do not round.** An amount with more decimals than the asset supports is an error the user sees, not something silently trimmed.
- **Validate addresses fully**, checksum included, before anything is signed. Stellar addresses go through `isStellarAddress` on the web and `engipay_core::stellar::parse_address` on the backend.
- **Only real assets.** A token is identified by its issuer or contract address, never by its name. Anyone can issue a token called USDC.
- **Every ledger change balances and is idempotent.** Use the ledger crate. Do not write to ledger tables directly.

### Keys and secrets

- **No secret ever enters the repository**: no keys, seed phrases, API keys or `.env` files, not even in tests. Test keys are generated from fixed bytes in the test itself.
- **Signing keys live only in the chain service.** The web app never sees a key: the user's own wallet signs.
- **Local signing keys are testnet-only.** `LocalTestnetSigner` refuses mainnet on purpose. Do not remove that check.

### Dependencies

- **Every new dependency needs a reason** in the pull request description. Prefer packages maintained by the Stellar Development Foundation, the Rust project, or the maintainers of libraries we already use.
- **Install with `--ignore-scripts`.** Dependency install scripts do not run in CI, and should not run on your machine either.
- **Lockfile changes get read in review.** Do not commit an unrelated lockfile churn.

EngiPay's own repository was compromised through a malicious build config in 2026. These rules exist because of that.

## Code style

- **Match the code around you**, including comment style: comments explain why, not what.
- **Rust:** `cargo fmt`, and clippy with warnings as errors. `unsafe` is forbidden workspace-wide. Avoid `unwrap` outside tests.
- **TypeScript:** strict mode. Names should say what a thing is. Components stay small, and logic that decides where money goes lives in `lib/` with tests.
- **User-facing text:** plain language. Error messages say what happened and what to do next.

## Commits and pull requests

Use a short prefix that says what kind of change it is:

```
feat(stellar): read memos from SEP-7 codes
fix(send): refuse amounts with more than 7 decimals on Stellar
docs: explain funding a testnet account
chore(deps): bump wagmi
```

A maintainer reviews every pull request. The `main` branch is protected: changes land through reviewed pull requests with passing CI, never by direct push.

## Issue labels

| Label | Meaning |
| --- | --- |
| `good first issue` | Small, well scoped, a good place to start |
| `stellar`, `base`, `web`, `backend` | Area of the code |
| `complexity: trivial`, `complexity: medium`, `complexity: high` | Rough size of the work |
| `needs design` | Agree on the approach in the issue before writing code |

## License

EngiPay is licensed under the [Apache License 2.0](LICENSE). By contributing, you agree that your contribution is licensed under the same terms.

## Conduct

Be kind and assume good intent. See [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

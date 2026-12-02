# Finance Tracker

Local-first personal finance tracker for desktop Linux, built in **Rust** with `iced` (`tiny-skia` software renderer), `suite-ui` (Dark Neumorphism), `suite-dbus` (XDG Desktop Portal), and bundled **SQLite** (schema v10).

## Architecture

Cargo workspace organized into three focused crates:

- **`crates/ft-domain`** — pure domain library (zero I/O, zero SQLite, zero UI): exact symmetric `i64` minor-unit money, strict anti-ambiguity Italian currency parser, `Decimal` FX/rate math with `MidpointAwayFromZero` (`ROUND_HALF_UP`), exact `BigUint` rational French/Italian/Bullet amortization (`AmortizationPolicy`), calendar math, `TrackingBoundaryPolicy`, and `PostingPolicy`.
- **`crates/ft-core`** — SQLite v10 persistence (`rusqlite` bundled with WAL + foreign-key enforcement + online backup API), `LedgerService` (sole accounting writer), accounts/categories/payees/FX/reporting/budgets/schedules/loans/forecasting/reconciliation/backup-restore, and `AppController`.
- **`crates/ft-ui`** — native Wayland/X11 desktop UI (`iced` 0.13 + `tiny-skia` + `suite-ui` + `suite-dbus`) implementing the Dark Neumorphism design system (`#141414` surface, `#ff6600` state accent, `DejaVu Sans`), all 9 views (Setup, Dashboard, Transactions, Accounts, Budgets, Forecast, Loans, Scheduled, Tools), background worker tasks for heavy I/O (backup/export/restore/CSV import), maintenance lock, close-request busy guard, and clean `SIGTERM`/`SIGINT` handling.

Audit history lives in [`docs/audits/`](docs/audits/).

## Key invariants

- `LedgerService` is the sole writer of accounting transactions and entries; corrections use guarded reversals.
- Zero financial floats (`f32`/`f64`) in domain and core logic; all money is persisted in `i64` minor units and calculated with `Decimal` / exact rationals.
- Fail-closed FX conversion across reporting, budgets, and forecasting.
- Zero-trust CSV reconciliation staging (UTF-8 / Windows-1252, rejecting UTF-16, NUL bytes, damaged UTF-8, and undefined cp1252 bytes).
- Rollback-safe backup/restore: read-only source verification, staging copy + migration + integrity check, automatic safety backup of live state, maintenance lock, and 30-backup retention.
- Canonical XDG paths (`~/.local/share/finance-tracker/finance.db`, `~/.config/finance-tracker/settings.json`).

## Strategic programming directive

`STRATEGIC_PROGRAMMING.md` is a binding project invariant. Every milestone requires full workspace validation (`fmt`, `clippy`, `test`, `build --release`) plus a recorded strategic review (`STRATEGIC`, `STRATEGIC AFTER CLEANUP`, or `BLOCKED`).

## Requirements

- Linux desktop (CachyOS/Arch + KDE Plasma Wayland is first-class)
- Rust toolchain (`cargo`, `rustc`, `clippy`, `rustfmt`)
- Sibling workspace `rust-suite-common` (`suite-ui`, `suite-dbus`, `suite-platform`)

## Build & Install

Builds the stripped `--release --locked` binary and installs it to `~/Programmi/Finance_Tracker/finance-tracker` along with the desktop entry in `~/.local/share/applications/finance-tracker.desktop`:

```bash
chmod +x install.sh
./install.sh
```

## Run

```bash
~/Programmi/Finance_Tracker/finance-tracker
```

Or directly from the repository:

```bash
cargo run --release --bin finance-tracker
```

## Validate

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
```

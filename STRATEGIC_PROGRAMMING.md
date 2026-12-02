# Strategic Programming Directive

Finance Tracker is developed under a strategic-programming rule inspired by John Ousterhout's *A Philosophy of Software Design*.

This directive is a project invariant, not optional guidance.

## Permanent rule

Every feature must optimize for the long-term cost of changing Finance Tracker, not merely for making the current task work.

A feature is incomplete if it works but leaves avoidable duplicated knowledge, hidden coupling, a second source of truth, a shallow abstraction, or a shortcut that makes the next change harder.

The project does not pursue speculative abstraction or big-design-up-front. Strategic work means small, continuous design investments justified by current complexity.

## Invariants

- Rust core/domain crates (`ft-domain` and `ft-core`) own business rules, canonical state and persistence.
- `ft-domain` is a pure domain crate with zero I/O, zero SQLite and zero UI dependencies.
- `LedgerService` is the only writer of accounting transactions and entries.
- Other workflows may stage evidence or metadata, but accounting mutations delegate to `LedgerService` atomically.
- Monetary persistence uses symmetric `i64` integer minor units; financial multiplication, division, percentage and FX math use `Decimal` (and exact `BigUint` rational arithmetic for French amortization); financial `float` (`f32`/`f64`) is prohibited in `ft-domain` and `ft-core`.
- User-entered transaction/budget/loan-principal/custom-payment amounts are unsigned, strictly positive monetary magnitudes. Economic direction belongs to transaction/posting semantics, never to a user-entered `+` or `-` sign. Signed monetary parsing remains available only for external data where the sign is part of the source evidence.
- Money parsing never guesses magnitude: a single separator followed by three digits that could be a thousands group is refused for currencies with fewer than three decimals, and trailing zeros are never dropped when they could hide a group.
- A posted transaction is corrected only by an explicit reversal owned by `LedgerService`; a reversal is refused for transactions owned by another workflow (loans, scheduled occurrences, reconciled bank rows), and archiving is refused while it would leave balances, schedules or loans contradictory.
- Temporal tracking-boundary semantics have one canonical policy (`TrackingBoundaryPolicy`).
- Posting capability rules have one canonical policy (`PostingPolicy`); presentation renders capabilities rather than re-deriving accounting decisions.
- Scheduled recurrence has one canonical owner (`ScheduledTransactionService`). Forecasting and other projections consume the scheduled service's read-only occurrence projection rather than reimplementing recurrence rules.
- Forecasting is a deterministic read model: it must not write ledger/schedule/loan state, must expose material assumptions, and must fail closed when a required financial conversion cannot be supported by canonical data.
- Known future obligations introduced by a domain module expose a read-only projection from their canonical owner when they materially affect forecasting; `ForecastService` consumes that projection rather than duplicating the domain algorithm.
- Loan contracts never persist a parallel outstanding balance. Outstanding principal is derived from the canonical linked `LIABILITY` ledger balance; contract metadata, effective rate history and payment-to-ledger links may be persisted.
- Loan amortization math has one pure canonical policy owner (`AmortizationPolicy` in `ft-domain`). `LoanService` orchestrates contract state and delegates arithmetic to that policy rather than encoding separate French/Italian/bullet formulas in posting, forecast or UI paths.
- Loan installment projection and posting consume the same canonical remaining-plan calculation. Principal repayment remains balance-sheet neutral in book-level flow semantics; interest is the expense component.
- Variable-rate history is effective-dated and append/update-only for future periods: a revision must never rewrite the rate applied to an already-posted installment. Future variable-rate projections use the latest effective known revision until another explicit revision exists; they do not invent future index values.
- Custom loan payments are explicit domain events. They must cover accrued interest and reduce principal; arrears, unpaid-interest capitalization, penalties and negative amortization are never inferred silently.
- Loan creation/account/policy capabilities are backend-owned; `ft-ui` renders allowed targets and policy values rather than inferring them from account types, currencies, balances or financial formulas.
- Backup/restore has one canonical core owner (`BackupService` + `BackupController`). Presentation may select files via native XDG Portal (`suite-dbus`) and orchestrate background tasks, but must not implement SQLite verification, migration, copying or replacement rules.
- A restore never writes an unverified external database directly over the live database. The source is opened read-only, verified, copied to staging, migrated to the current schema and integrity-checked before any live-file replacement.
- Every restore creates a verified safety backup of the current live state before replacement. The final swap is rollback-safe and must either reopen the prepared database or restore the previous live database.
- Restore preparation, SQLite backup copying, migrations and full integrity checks run off the GUI thread via background tasks. The final UI-thread phase is limited to checkpoint/close, a lightweight schema guard, atomic file swap and reopen.
- While restore preparation is active, normal application mutations are blocked by an explicit maintenance state so committed changes cannot be made after the safety snapshot and then lost at swap time.
- Backup/export/restore operations are serialized. A prepared restore reserves the backup lifecycle through finalization or cancellation; another persistence snapshot operation cannot interleave with it.
- Normal application shutdown must not race an active backup/restore worker. The native window blocks normal close while owned background persistence I/O is active.
- `AppController` coordinates; it must not accumulate SQL or become the owner of domain rules.
- `ft-ui` owns presentation and temporary UI state only; zero SQL, zero financial floats, and zero `unwrap()`/`expect()`/`panic!()` on external input, DB, I/O or D-Bus calls.
- Database migrations are separated from database connection/lifecycle responsibilities.
- Prefer a small number of deep modules over many shallow wrappers, repositories, factories or interfaces.
- Do not introduce abstractions without a current source of complexity they remove.

## Mandatory milestone strategic review

A milestone is not complete until its functional tests are green **and** this review has been performed.

For every milestone, step back from the feature and inspect the whole project. Record the answers in the milestone/PR notes.

1. **Sources of truth:** Did the milestone introduce a second owner for any important state or rule?
2. **Duplication:** Is domain knowledge now encoded in more than one module or layer?
3. **Information leakage:** Does a caller need to know implementation details that should be hidden behind a deeper module?
4. **Module depth:** Did we create shallow forwarding layers or split one coherent responsibility unnecessarily?
5. **Controller/UI leakage:** Did SQL, domain decisions, financial math or persistence move upward into orchestration or presentation?
6. **General-purpose design:** Can the new abstraction handle the natural nearby cases without being tailored to a single UI path?
7. **Error model:** Are errors explicit, fail-closed where financial correctness requires it, and owned by the right layer?
8. **State transitions and atomicity:** Can partial failure leave contradictory state? Are cross-service writes transactionally coherent?
9. **Concurrency/lifecycle:** Can the new work block the GUI thread, leak resources or create shutdown races?
10. **Tests as architecture:** What invariant could regress silently later, and should it become a permanent automated test?
11. **Complexity budget:** Did the milestone make the system easier or harder to understand and modify overall?
12. **Strategic cleanup:** If complexity increased, perform the smallest coherent refactor now rather than deferring routine design debt.

The review outcome must be one of:

- **STRATEGIC — no cleanup required**
- **STRATEGIC AFTER CLEANUP — cleanup completed in the milestone**
- **BLOCKED — milestone is not complete until named architectural debt is resolved**

Routine design debt discovered by this review must not be moved to a vague future backlog merely to close the milestone. Deferral is acceptable only for a deliberate product tradeoff with a concrete reason and boundary documented in the milestone notes.

## Definition of done

Before a milestone is declared complete:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
```

Then perform the mandatory strategic review above. Green tests without the review are not milestone completion.

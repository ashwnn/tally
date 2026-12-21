# Contributing to Tally

## Add or improve a statement parser

1. Keep real statements in the ignored `local-statements/` directory or outside the checkout. Use them locally to validate the parser. Put fabricated extracts or generated statements in `tests/fixtures/`. Use synthetic names, addresses, account numbers, references, dates, and balances in fixtures and expected outputs.
2. Implement `StatementParser` in a module under `src/import/`. Use a stable, unique parser name, specify its version, and register it in `all_parsers()` in `src/import/mod.rs`. Registration makes the parser available to both the desktop importer and the CLI.
3. Identify statements using content markers such as the institution, statement heading, and transaction column labels. Score confirming evidence high and conflicting evidence zero. Automatic selection requires a score of at least 0.80 and confirmation if another eligible parser is less than 0.05 behind. Check detection with a renamed file and with a similar statement from a different account type.
4. For PDFs, reuse the positioned text in `parse_pdf` and the supplied plain text in `detect_pdf`. See the RBC card parser for how the direct `parse` and `detect` methods delegate to these shared paths. Keep the configured PDF size and page limits in effect.
5. Parse the account identifier, currency, statement period and balances, and all transaction rows. Preserve printed dates, posting dates, references and FX details where available. Store amounts as integer cents, with money out negative and money in positive. Test wrapped rows, continuation pages, and credits when your format supports them. Compare row counts and fields as well as balance reconciliation.
6. Run `cargo test --locked --test parser_snapshots` and `cargo test --locked`. Locally test auto-detection with `cargo run --release -- --data-dir target/parser-check import --no-ollama local-statements/example.pdf`. Add `--parser your_parser_name` to test explicit selection.

## Verify changes

Run the full local gate before pushing:

```powershell
scripts/verify.ps1
```

This mirrors the CI pipeline exactly: `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked` (which includes the visual layout audit in `tests/visual_ui.rs`), `cargo audit`, and the site production build. Use `-SkipSite` when a change cannot affect `site/`.

Note: the CI workflow in `.github/workflows/ci.yml` is currently untested scaffolding — it was added while GitHub Actions credits were unavailable and has not yet executed on hosted runners. Until it is enabled, the local script above is the canonical quality gate.

## Submit a pull request

Fork the repository, create a branch, and open a pull request against the default branch. In the description include the institution, supported layout, detection markers, synthetic coverage, and local validation results. Keep original statements and transaction details out of pull requests, screenshots, snapshots, and logs.

Start with the copy-paste prompt in the [README](README.md#add-a-statement-format-with-an-agent) and give your coding agent local paths to samples. Have it use synthetic public tests and report coverage, counts, reconciliation, and known layout limits without copying personal statement content into the contribution.

## Publish a release

Update the package version in `Cargo.toml`, run `cargo check` to refresh `Cargo.lock`, and merge both files into `main`. The Release workflow tests the project, builds the Windows x64 ZIP, and publishes it with generated release notes and a SHA-256 checksum. Versions already released are skipped. Maintainers can also run the workflow manually from `main` to retry an unpublished version.

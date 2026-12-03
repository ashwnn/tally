# Tally

A local desktop ledger for turning bank statements into a clearer view of your finances. Import statements, review transactions, and explore your spending without creating an account or uploading your ledger to a hosted service.

[Website and screenshots](https://ashwnn.github.io/tally/) | [Download for Windows](https://github.com/ashwnn/tally/releases/latest) | [Usage reference](docs/usage.md) | [Contributing](CONTRIBUTING.md)

## What Tally does

- **Import and reconcile:** Bring in supported PDF and CSV statements, check balances, and skip duplicate transactions from overlapping imports.
- **Review and categorize:** Search or create categories, set merchant rules, and correct uncertain transactions. Tally can learn from your corrections using an in-process model.
- **Explore your finances:** See spending by category or merchant, recurring charges, monthly cash flow, burn rate, and projections toward a net worth goal.
- **Use your own tools:** Work in the desktop app, use the CLI, or connect an MCP client to your local ledger. Optional local AI backends are documented in the [usage reference](docs/usage.md).

## Supported statements

| Institution | Format |
| --- | --- |
| RBC | Chequing and savings PDFs; Visa and Mastercard PDFs |
| Amex Canada | Transaction CSV exports |

Statement layouts can change. Review imported rows and reconciliation results, especially when importing a new layout. To add another format, see [Add a statement format with an agent](#add-a-statement-format-with-an-agent).

## Get started

### Windows download

1. Download the Windows ZIP from [Releases](https://github.com/ashwnn/tally/releases/latest) and extract it.
2. Run `tally.exe`, then select statements to import.
3. Check the import results, review uncertain transactions, and explore your ledger.

The release includes a SHA-256 checksum file. PDFium is optional; Tally falls back to its built-in PDF extractor when the library is unavailable. See the [usage reference](docs/usage.md) for optional PDFium setup.

### Build from source

Install stable Rust and your operating system's native build tools, then run:

```sh
cargo run --locked --release -- gui
```

To run tests, use `cargo test --locked`. The [usage reference](docs/usage.md) covers the CLI, MCP configuration, local AI, and backups.

## Local data and backups

Tally stores its ledger locally. Optional AI services run locally as described in the usage guide. Keep your statement files and backups private, and make a separate backup before changing or moving your data. The CLI supports encrypted backups and restoration; see [usage](docs/usage.md#cli-commands).

## Contribute

Contributions are welcome. Read the [contributor guide](CONTRIBUTING.md) for parser registration, synthetic fixtures, and verification. Run `cargo test --locked` before opening a pull request. Screenshots on the [website](https://ashwnn.github.io/tally/) use a synthetic demo ledger.

## Add a statement format with an agent

1. Clone this repository and open it in your coding agent.
2. Keep sample statements on your machine. Give the agent their local paths. The `local-statements/` directory is ignored by Git.
3. Paste the prompt below, replace the placeholders, and review the generated changes before opening a pull request.

```text
Add or fix a Tally parser for [bank, account type, and PDF or CSV format].
My local sample files are [paths]. Read AGENTS.md and CONTRIBUTING.md first.
Inspect the samples locally. Register the parser and make auto-detection use
statement content. Verify the account, dates, balances, and every transaction
against the samples, including signs, posting dates, references, and FX where
present. Add a synthetic regression fixture, then run cargo test --locked.
Keep my original files and personal statement details out of the diff, tests,
snapshots, logs, and PR text. Report detection and reconciliation results.
```

[Contributor guide](CONTRIBUTING.md) | [MIT license](LICENSE)

# Tally

Tally is an open-source desktop ledger for importing bank statements, reviewing transactions, and exploring your finances locally.

[Download for Windows](https://github.com/ashwnn/tally/releases/latest) | [Website and screenshots](https://ashwnn.github.io/tally/) | [Documentation](https://ashwnn.github.io/tally/docs.html) | [Contributing](CONTRIBUTING.md)

## Get started

1. Download the Windows x64 ZIP from [Releases](https://github.com/ashwnn/tally/releases/latest), extract it, and open `tally.exe`.
2. Drag your statements into Tally. Confirm the account and check the import results.
3. In **Review**, confirm uncertain categories. Under **Over $50**, enter a reason or choose **Impulse**. This is separate from categorization and never changes spending totals. Transfers and card payments are excluded.
4. **Spending** opens by default after the first import. Pick an ending month and a range such as 2M to see that month and the one before it. The latest month runs through the last transaction date.
5. In **Goals**, compare your recent saving pace with the monthly contribution needed for a net worth milestone. The emergency fund compares liquid balances with your chosen number of months of essential expenses.

### Local categorization

Rules and merchant memory run first. The built-in Rust classifier learns from corrections and requires no model download. Select **Settings → Local models → In-App Micro-Model Only** to use it without a server. If you configure a local model such as Qwen, the built-in classifier fills in missing results and flags strong disagreements for review.

## Features

- Import supported statements, reconcile balances, and skip duplicate transactions.
- Search and create categories, set merchant rules, and teach categorization from corrections.
- Explore spending by month, category, or merchant, and identify recurring charges.
- Track cash flow, burn rate, runway, and progress toward a net worth goal.
- Use the CLI, encrypted backups, or the local MCP server alongside the desktop app.

Tally stores the ledger on your computer and does not require a Tally account. Note that the live ledger is plaintext SQLite at rest in default builds — exported backups and archived statements are encrypted, and the [privacy matrix](docs/usage.md#privacy-and-data-protection) explains exactly what is protected how, including what MCP clients can access. See the [documentation](https://ashwnn.github.io/tally/docs.html) for setup, backups, and integrations.

## Supported statements

| Institution | Format |
| --- | --- |
| RBC | Chequing, savings, Visa, and Mastercard PDFs |
| Amex Canada | Transaction CSV exports |

The importer detects formats from statement content and asks for confirmation when detection is uncertain. Review the transaction count, details, and reconciliation result when importing a new layout.

## Add a statement format with an agent

Clone Tally and open it in your coding agent. Keep real statements outside the checkout or in the ignored `local-statements/` directory, then paste this prompt with your bank and local file paths.

```text
Add or fix a Tally parser for [bank, account type, and PDF or CSV format].
My local samples are [paths]. Read AGENTS.md and CONTRIBUTING.md first.
Use content-based auto-detection and register the parser. Verify account,
period, balances, and all transaction rows against the local samples,
including amount signs, dates, references, and FX where present.
Add synthetic regression fixtures and run cargo test --locked. Keep real
statements and personal details out of the diff, snapshots, logs, and PR.
Report detection and reconciliation results and prepare a pull request.
```

Review the changes before submitting. The [contributor guide](CONTRIBUTING.md) explains registration, testing, and release procedures.

## Build from source

Install stable Rust and your platform's native build tools, then run:

```sh
git clone https://github.com/ashwnn/tally.git
cd tally
cargo run --locked --release -- gui
```

Run `cargo test --locked` to test the Rust project. The [usage guide](docs/usage.md) covers the CLI, optional PDFium, local AI, and MCP setup.

[MIT license](LICENSE)

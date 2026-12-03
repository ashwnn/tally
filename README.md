# Tally

Tally is a desktop ledger for people who want to work from bank statements they already have. It imports PDF and CSV files, helps you categorize transactions, and shows how spending, cash flow, and net worth change over time. The ledger runs on your computer and requires no Tally account.

[Download for Windows](https://github.com/ashwnn/tally/releases/latest) | [Website and screenshots](https://ashwnn.github.io/tally/) | [Online docs](https://ashwnn.github.io/tally/docs.html) | [Contributing](CONTRIBUTING.md)

## Get started

1. Download and extract the Windows x64 ZIP from [Releases](https://github.com/ashwnn/tally/releases/latest), then open `tally.exe`.
2. Drag statements into Tally. Check the detected account and the reconciliation result.
3. Open **Review Queue** to categorize uncertain transactions, then use **Spending** or **Burn & Cash Flow** to explore the ledger.

### Supported statement formats

| Institution | Format |
| --- | --- |
| RBC | Chequing, savings, Visa, and Mastercard statements in PDF |
| Amex Canada | Transaction exports in CSV |

Parsed statements can include posting dates, references, and foreign-currency details where the source provides them. The importer skips duplicate transactions from overlapping statements and asks for confirmation when format detection is ambiguous.

## What you can do

- **Review and categorize.** Search or create categories, set merchant rules, and teach Tally from your corrections.
- **Explore spending.** Compare months, drill into categories and merchants, and find recurring charges.
- **Track cash flow and goals.** See burn rate, savings, runway, and projections toward a net worth goal.
- **Use the ledger with other local tools.** Tally includes a CLI, encrypted backup and restore, and a local MCP server. See the [usage guide](docs/usage.md).

## Add a statement format with an agent

Clone the repo, open it in your coding agent, and paste the prompt below. Replace the placeholders with the bank, format, and local sample paths. Keep real statements outside the checkout or in the ignored `local-statements/` directory.

```text
Add or fix a Tally parser for [bank, account type, and PDF or CSV format].
My local samples are [paths]. Read AGENTS.md and CONTRIBUTING.md first.
Use content-based auto-detection and register the parser. Verify account,
period, balances, and all transaction rows against the local samples,
including amount signs, dates, references, and FX where present.
Add synthetic regression fixtures and run cargo test --locked. Keep real
statements and personal details out of the diff, snapshots, logs, and PR.
Report the detection and reconciliation results and prepare a pull request.
```

Review the parser and test results before submitting the PR. See the [contributor guide](CONTRIBUTING.md) for the registration and fixture conventions.

## Build from source

With stable Rust and native build tools installed:

```sh
git clone https://github.com/ashwnn/tally.git
cd tally
cargo run --locked --release -- gui
```

Run `cargo test --locked` to check the Rust project. The [usage guide](docs/usage.md) covers optional PDFium and local AI setup.

[MIT license](LICENSE)

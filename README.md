# Tally

Tally is an offline desktop ledger for making sense of your bank statements. Import a folder of statements, review the transactions Tally couldn't categorize confidently, and see where your money went across accounts.

## What you can do

- **Import and reconcile statements.** Drag in PDFs or CSVs, check that transactions reconcile to the statement balances, and skip duplicates when imports overlap.
- **Categorize spending.** Search or create categories in Review, teach Tally from your corrections, and create rules for repeat merchants. Automatic categorization can run locally without an external model.
- **Explore your finances.** Break spending down by category or merchant, spot recurring charges, compare monthly cash flow and burn rate, and project progress toward a net worth goal.
- **Work with your ledger locally.** Use the desktop UI or CLI, or connect an MCP client to the local ledger.

| Institution | Supported statements |
| --- | --- |
| RBC | Chequing and savings PDFs, Visa and Mastercard PDFs |
| Amex Canada | Transaction CSV exports |

## Screenshots

All screenshots use a synthetic demo ledger.

<details>
<summary>Spending trends</summary>

![Tally spending trends with monthly spending charts and category filters](docs/screenshots/spending-trends.png)

</details>

<details>
<summary>Burn rate and cash flow</summary>

![Tally burn rate dashboard with monthly cash flow and runway](docs/screenshots/burn-and-cash-flow.png)

</details>

<details>
<summary>Transaction review</summary>

![Tally review queue with transactions grouped by merchant](docs/screenshots/review.png)

</details>

<details>
<summary>Statement upload</summary>

![Tally upload dialog showing staged statement files and import options](docs/screenshots/upload.png)

</details>

## Run locally

Install stable Rust and the native build tools for your operating system. From the repository root, run:

```sh
cargo run --locked --release -- gui
```

See the [usage reference](docs/usage.md) for CLI commands, local AI, and MCP setup.

## Contribute

Run `cargo test --locked` before opening a pull request. The [contributor guide](CONTRIBUTING.md) covers parser registration, synthetic fixtures, and local verification.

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

[Contributor guide](CONTRIBUTING.md) · [MIT license](LICENSE)

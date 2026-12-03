# Tally

Tally is an offline desktop app for importing bank statements, categorizing transactions, and tracking spending, cash flow, and net worth. It currently supports RBC chequing, savings, and credit card PDFs, plus Amex Canada CSV exports.

## Run locally

Install stable Rust and the native build tools for your operating system, then run:

```sh
cargo run --locked --release -- gui
```

See the [usage reference](docs/usage.md) for CLI commands, local AI, and MCP setup.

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

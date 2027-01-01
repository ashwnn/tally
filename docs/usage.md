# Tally usage reference

## Build, CLI, and integrations

### Build & Launch Desktop GUI

```bash
cargo run --release
```

Or run the compiled release binary directly (`target/release/tally` / `target\release\tally.exe`).

### CLI Commands

```bash
# Import one or more RBC PDF / Amex CSV statements
tally import path/to/Amex_card-1234_Statement.csv path/to/SAVINGS_1234.pdf

# Import an Amex export with no account digits into an existing Amex card (ID 42)
tally import --account 42 path/to/Amex_Statement.csv

# List transactions or filter the review queue
tally list --limit 50
tally list --review-only

# Run categorization cascade on uncategorized rows
tally categorize

# Inspect local AI backend status, llama-server/GGUF discovery, micro-model & learning stats
tally ai-status

# View burn rate, cash flow, runway, and net worth
tally stats --months 12

# Generate grounded goal recommendations or ask a question
tally advise --target-dollars 250000 --target-year 2031
tally ask "Why was June expensive?"

# Export ledger CSV and encrypted backup (.tally.enc)
tally export-csv ledger.csv
tally backup tally-backup.tally.enc --passphrase "your-passphrase"
tally restore-backup tally-backup.tally.enc restored.db --passphrase "your-passphrase"
# Without --passphrase, the TALLY_BACKUP_PASSPHRASE environment variable is used,
# otherwise one line is read from stdin (keeps the passphrase out of shell history)

# Benchmark categorization accuracy on a labelled dataset
tally benchmark tests/fixtures/labelled_categorization_set.json --no-ollama

# Start the local MCP JSON-RPC 2.0 server over stdio
tally mcp
```

### MCP Client Configuration Snippet

Paste into Claude Desktop, Cursor, or Antigravity (or copy directly from **Settings → MCP Server**):

```json
{
  "mcpServers": {
    "tally": {
      "command": "/path/to/tally",
      "args": ["mcp"]
    }
  }
}
```

Pass `"--data-dir", "/path/to/data"` before `"mcp"` if using a custom data directory.

### Optional: PDFium, `llama.cpp` & Ollama Setup

- **PDFium**: Place `pdfium.dll` (Windows), `libpdfium.dylib` (macOS), or `libpdfium.so` (Linux) beside the binary for native PDFium extraction; otherwise the built-in pure-Rust `lopdf` coordinate extractor is used automatically.
- **Managed `llama.cpp`**: Place `llama-server` and a `.gguf` model in your PATH or configure paths in **Settings → Local AI**.
- **Ollama**: Install Ollama locally and pull your pinned models (configurable in **Settings → Local AI**):
  ```bash
  ollama pull qwen2.5:7b-instruct
  ollama pull nomic-embed-text:latest
  ```

---

## Privacy and data protection

Tally has no account, no telemetry, and no cloud service of its own. Different artifacts on disk have different protection levels, and it is worth understanding exactly which is which:

| Artifact | Protection |
| --- | --- |
| Live ledger (`tally.db` in the data directory) | **Plaintext SQLite at rest** in default builds, including the published Windows release. Protected only by your OS user permissions and any full-disk encryption you use. Building with `--features sqlcipher` encrypts the ledger under the machine-local master key instead, but that is a custom-build option, not how releases ship. Treat the data directory like the sensitive document it is. |
| Archived source statements | Encrypted with ChaCha20-Poly1305 under a master key stored in the OS keychain (or a local keyfile fallback). The key is machine-local: copying the data directory to another machine does **not** make archives decryptable there. |
| Exported backups (`.tally.enc`) | Encrypted with ChaCha20-Poly1305 under a key derived from your passphrase with Argon2. Portable across machines — anyone with the file and passphrase can restore it, so store both carefully. |
| MCP tool output | Depends entirely on the MCP client you connect. |

### Asking about your finances over MCP

| Question | Read-only tool |
|---|---|
| Which statement periods did I import? | `list_statements` (reconciliation is as of import) |
| Which card payments have both sides? | `list_transfers` (follow `other_entry_id`; null means no linked partner) |
| Which purchases over $50 need reflection? | `list_purchase_reviews` (status only, no reason text) |
| Am I likely to exceed my limits? | `get_budget_status` (latest transaction date, plus suggestions) |
| How much more should I save? | `get_goal_progress` (today, including emergency fund coverage) |

These tools return `items` and `next_offset`. Pass `limit` (1–100, default 25) and the previous `next_offset` as `offset` until it is null. Amounts are in cents. `get_spending_summary` also reports the previous daily average and each merchant's current and previous 30-day pace, using equal-length windows. A pace is a projection, not an additional expense.

### MCP data-sharing caveats

The MCP server transport is local stdio and Tally never opens a network port for it. However:

- **The client decides where data goes next.** If you connect a cloud-connected client such as Claude Desktop, Cursor, or Antigravity, the ledger content returned by tools (transactions, merchant names, balances, notes) can leave your machine as part of that client's model context. Connect only clients whose data handling you accept, or use a self-hosted/local client.
- **Some tools write.** `classify_transaction` (including merchant-wide application) and `run_categorization` modify the ledger. Any connected client can invoke them — treat MCP client configuration as trusted access to your ledger.
- There is currently no read-only or redacted mode; if you only want local model assistance without ledger access, use the in-app advisor instead.

---

## Testing & Visual UI Verification

```bash
# Run full test suite (unit, integration, insta snapshots, proptests, visual UI)
cargo test

# Run the headless visual testing & screenshot framework (renders PNGs + layout audit JSON)
cargo test --test visual_ui
```

The test suite includes unit tests across all modules, `insta` snapshot tests for Amex CSV and RBC Savings/Chequing/Credit Card PDFs, `proptest` property tests (sign normalization, year rollover, deduplication fingerprints, PMT monotonicity), end-to-end integration tests, MCP protocol tests, and a pure-Rust headless `egui` software-rasterized visual test suite (`target/visual_tests/audit_report.json`).

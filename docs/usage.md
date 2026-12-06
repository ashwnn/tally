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
tally import path/to/Amex_Statement.csv path/to/SAVINGS_1234.pdf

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

## Testing & Visual UI Verification

```bash
# Run full test suite (unit, integration, insta snapshots, proptests, visual UI)
cargo test

# Run the headless visual testing & screenshot framework (renders PNGs + layout audit JSON)
cargo test --test visual_ui
```

The test suite includes unit tests across all modules, `insta` snapshot tests for Amex CSV and RBC Savings/Chequing/Credit Card PDFs, `proptest` property tests (sign normalization, year rollover, deduplication fingerprints, PMT monotonicity), end-to-end integration tests, MCP protocol tests, and a pure-Rust headless `egui` software-rasterized visual test suite (`target/visual_tests/audit_report.json`).

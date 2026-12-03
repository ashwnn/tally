import { useEffect } from "react";
import { createRoot } from "react-dom/client";
import { Button } from "@/components/button";
import "./styles/globals.css";
import "./styles/site.css";
import "./styles/docs.css";

const repo = "https://github.com/ashwnn/tally";
const sections = [
  ["install", "Install Tally"],
  ["formats", "Supported formats"],
  ["import", "Import and reconcile"],
  ["troubleshooting", "Troubleshooting"],
  ["storage", "Local data and backups"],
  ["cli", "Command-line reference"],
  ["integrations", "Local AI and MCP"],
  ["parsers", "Contribute a parser"],
];

function Docs() {
  useEffect(() => {
    document.getElementById(window.location.hash.slice(1))?.scrollIntoView();
  }, []);

  return (
    <>
      <header className="site-header">
        <div className="container nav">
          <a className="brand" href="./">
            <img
              src={import.meta.env.BASE_URL + "favicon.png"}
              alt=""
              width={30}
              height={30}
            />
            Tally
          </a>
          <nav aria-label="Main navigation">
            <a href="./#screenshots">Screenshots</a>
            <a href="./docs.html" aria-current="page">
              Docs
            </a>
            <a href={repo}>GitHub</a>
          </nav>
          <Button href={repo + "/releases/latest"} size="sm">
            Download
          </Button>
        </div>
      </header>
      <main className="container docs">
        <aside className="docs-sidebar">
          <nav aria-label="On this page">
            {sections.map(([id, title]) => (
              <a key={id} href={"#" + id}>
                {title}
              </a>
            ))}
          </nav>
        </aside>
        <article className="docs-content">
          <h1>Tally documentation</h1>
          <p className="docs-intro">
            Set up your ledger, verify imported statements, and build support
            for another bank.
          </p>

          <section id="install">
            <h2>Install Tally</h2>
            <h3>Windows x64</h3>
            <ol>
              <li>
                Download the ZIP from{" "}
                <a href={repo + "/releases/latest"}>GitHub Releases</a> and
                extract it.
              </li>
              <li>
                Open <code>tally.exe</code> and select <strong>Import</strong>.
              </li>
            </ol>
            <p>
              Releases include <code>SHA256SUMS.txt</code>. To verify the
              download, compare the listed hash with the output of{" "}
              <code>Get-FileHash</code>:
            </p>
            <pre>
              <code>
                Get-FileHash -Algorithm SHA256 ./tally-*-windows-x86_64.zip
              </code>
            </pre>
            <h3>Build from source</h3>
            <p>
              Install stable Rust and your platform’s native build tools, then
              run:
            </p>
            <pre>
              <code>
                {
                  "git clone https://github.com/ashwnn/tally.git\ncd tally\ncargo run --locked --release -- gui"
                }
              </code>
            </pre>
          </section>

          <section id="formats">
            <h2>Supported formats</h2>
            <table>
              <thead>
                <tr>
                  <th scope="col">Institution</th>
                  <th scope="col">Statement formats</th>
                </tr>
              </thead>
              <tbody>
                <tr>
                  <th scope="row">RBC</th>
                  <td>Chequing, savings, Visa, and Mastercard PDFs</td>
                </tr>
                <tr>
                  <th scope="row">Amex Canada</th>
                  <td>Transaction activity CSV exports</td>
                </tr>
              </tbody>
            </table>
            <p>
              Auto-detection uses the contents of the statement. If formats
              score closely or detection is weak, Tally asks you to choose a
              parser. Screen captures and image-only scans may have no usable
              text layer.
            </p>
          </section>

          <section id="import">
            <h2>Import and reconcile</h2>
            <ol>
              <li>
                Drop statement files into Tally or select them in{" "}
                <strong>Import</strong>.
              </li>
              <li>
                Check the detected account and statement period. When prompted,
                select the format and account before retrying.
              </li>
              <li>
                Check the imported row count and reconciliation. Where the
                statement provides opening and closing balances, Tally checks
                whether the parsed transactions explain the difference.
              </li>
              <li>
                Open <strong>Review Queue</strong> to assign categories to
                uncertain transactions. Review and correct them before using the
                spending reports.
              </li>
            </ol>
            <p>
              Tally skips exact file duplicates and can deduplicate overlapping
              transactions. A reconciled balance is worth checking alongside row
              dates, amounts, and descriptions.
            </p>
          </section>

          <section id="troubleshooting">
            <h2>Troubleshooting</h2>
            <dl>
              <dt>Bank download error or invalid PDF</dt>
              <dd>
                Open the file in a PDF viewer. If the bank returned an error
                page or a <code>DOCS-000</code> message, download the original
                statement again.
              </dd>
              <dt>Password-protected or image-only PDF</dt>
              <dd>
                If the PDF requires an opening password, export an unlocked copy
                locally if your bank allows it. Use the original text-based
                download for scanned statements.
              </dd>
              <dt>Unrecognized or unreconciled statement</dt>
              <dd>
                Check the selected parser and account, then compare the first
                and last rows and any payments, refunds, or page breaks with the
                statement. An unfamiliar layout may need a new parser or a
                parser fix.
              </dd>
            </dl>
          </section>

          <section id="storage">
            <h2>Local data and backups</h2>
            <p>
              Tally stores your ledger in <code>ledger.db</code> under the app
              data directory. You can choose a separate ledger using{" "}
              <code>tally --data-dir ./demo gui</code>. Original statement files
              are archived separately from the ledger.
            </p>
            <p>
              Use <strong>Settings</strong> to export transactions as CSV or
              make a passphrase-encrypted ledger backup. Keep the passphrase and
              original statements separately. CSV exports contain readable
              transaction data.
            </p>
          </section>

          <section id="cli">
            <h2>Command-line reference</h2>
            <p>
              Run these with <code>tally</code> on your PATH, or use the
              executable’s full path. On Windows PowerShell, use{" "}
              <code>./tally.exe</code> from the extracted directory.
            </p>
            <pre>
              <code>
                {
                  "tally import statement.pdf transactions.csv --no-ollama\ntally list --review-only\ntally stats --months 12\ntally ai-status\ntally export-csv ledger.csv"
                }
              </code>
            </pre>
            <p>
              Use <code>tally --help</code> for a command list and{" "}
              <code>tally import --help</code> for parser overrides and import
              options.
            </p>
          </section>

          <section id="integrations">
            <h2>Local AI and MCP</h2>
            <p>
              Tally has an in-app categorization model. You can also configure
              local llama.cpp or Ollama in <strong>Settings</strong>. Use{" "}
              <code>tally ai-status</code> to inspect the active backend.
            </p>
            <p>
              A compatible MCP client can run Tally over standard input and
              output. Point the command at your executable and add{" "}
              <code>mcp</code> as an argument:
            </p>
            <pre>
              <code>
                {JSON.stringify(
                  {
                    mcpServers: {
                      tally: { command: "/path/to/tally", args: ["mcp"] },
                    },
                  },
                  null,
                  2,
                )}
              </code>
            </pre>
            <p>
              With a custom ledger directory, put <code>--data-dir</code> and
              its path before <code>mcp</code>. The connected client can access
              ledger data through Tally, so check how that client handles tool
              results.
            </p>
          </section>

          <section id="parsers">
            <h2>Contribute a parser</h2>
            <p>
              Clone Tally, open the checkout in your coding agent, and give it
              local example paths. Use the{" "}
              <a href="./#contribute">copyable parser prompt</a> to get started.
            </p>
            <p>
              Register the parser, identify the format by content, and compare
              row counts, dates, signs, references, and reconciliation against
              your samples. Add synthetic regression fixtures and run{" "}
              <code>cargo test --locked</code> before opening a pull request.
            </p>
            <p>
              <a href={repo + "/blob/main/CONTRIBUTING.md"}>
                Read the full contributor guide
              </a>
            </p>
          </section>
        </article>
      </main>
      <footer className="site-footer">
        <div className="container footer-links">
          <a className="brand" href="./">
            Tally
          </a>
          <nav aria-label="Footer">
            <a href={repo}>GitHub</a>
            <a href={repo + "/blob/main/docs/usage.md"}>CLI usage guide</a>
          </nav>
        </div>
      </footer>
    </>
  );
}

createRoot(document.getElementById("root")!).render(<Docs />);

import { useState } from "react";
import { createRoot } from "react-dom/client";
import { Code02, Copy01, Download01, LayersThree01, Monitor01 } from "@untitledui/icons";
import { Tab, TabList, TabPanel, Tabs } from "react-aria-components";
import { Button } from "@/components/button";
import "./styles/globals.css";
import "./styles/site.css";

const repository = "https://github.com/ashwnn/tally";
const download = repository + "/releases/latest";
const asset = (path: string) => import.meta.env.BASE_URL + path;

const screenshots = [
    { id: "spending-trends", title: "Spending", alt: "Spending trends with category filters and cumulative spending charts" },
    { id: "burn-and-cash-flow", title: "Cash flow", alt: "Monthly cash flow and burn-rate charts with runway metrics" },
    { id: "review", title: "Review", alt: "Review queue grouping transactions by merchant for categorization" },
    { id: "upload", title: "Import", alt: "Statement import dialog with staged PDF and CSV files" },
];

const features = [
    { title: "Local and private", Icon: Monitor01, description: "Your ledger lives on your computer. There’s no Tally account to set up." },
    { title: "Import, review, and explore", Icon: LayersThree01, description: "Reconcile statements, categorize transactions, and see trends across your accounts." },
    { title: "Open source", Icon: Code02, description: "Build from source, inspect how imports work, or contribute a parser for your bank." },
];

const parserPrompt = "Add or fix a Tally parser for [bank, account type, format]. My local samples are [paths]. Read AGENTS.md and CONTRIBUTING.md. Register the parser, test content-based detection and reconciliation, and run cargo test --locked. Use synthetic public fixtures and keep my data out of the diff and PR.";

function Screenshot({ shot, eager = false }: { shot: typeof screenshots[number]; eager?: boolean }) {
    return (
        <img
            className="app-image"
            src={asset("screenshots/" + shot.id + ".png")}
            alt={shot.alt}
            width={1280}
            height={820}
            loading={eager ? "eager" : "lazy"}
            fetchPriority={eager ? "high" : undefined}
        />
    );
}

function ParserContribution() {
    const [status, setStatus] = useState("");

    async function copyPrompt() {
        try {
            await navigator.clipboard.writeText(parserPrompt);
            setStatus("Copied");
        } catch {
            setStatus("Select the prompt to copy it.");
        }
    }

    return (
        <section id="contribute" className="container contribution">
            <div>
                <h2>Contribute a statement parser</h2>
                <p>Tally supports RBC PDFs and Amex Canada CSVs. Use your coding agent to add another bank or improve an existing parser. Share synthetic tests and keep real statements on your computer.</p>
                <a href={repository + "/blob/main/CONTRIBUTING.md"}>Read the contributor guide</a>
            </div>
            <div className="prompt">
                <div className="prompt-header">
                    <h3>Parser prompt</h3>
                    <Button color="secondary" size="sm" iconLeading={Copy01} onPress={copyPrompt}>Copy prompt</Button>
                </div>
                <pre>{parserPrompt}</pre>
                <div role="status" className="copy-status">{status}</div>
            </div>
        </section>
    );
}

function App() {
    return (
        <>
            <header className="site-header">
                <div className="container nav">
                    <a className="brand" href="#top"><img src={asset("favicon.png")} alt="" width={30} height={30} />Tally</a>
                    <nav aria-label="Main navigation">
                        <a href="#features">Features</a>
                        <a href="#screenshots">Screenshots</a>
                        <a href="./docs.html">Docs</a>
                        <a href="#contribute">Contribute</a>
                    </nav>
                    <Button href={download} size="sm">Download</Button>
                </div>
            </header>
            <main id="top">
                <section className="container hero">
                    <div>
                        <h1>Your finances, on your computer.</h1>
                        <p>Tally is an offline desktop ledger. Import bank statements, review transactions, and see where your money goes across accounts.</p>
                        <div className="hero-actions">
                            <Button href={download} size="lg" iconLeading={Download01}>Download for Windows</Button>
                            <Button href={repository} color="secondary" size="lg">View source</Button>
                        </div>
                    </div>
                    <Screenshot shot={screenshots[0]} eager />
                </section>
                <section id="features" className="container feature-list" aria-label="Features">
                    {features.map(({ title, Icon, description }) => (
                        <article key={title}>
                            <Icon className="feature-icon" aria-hidden="true" />
                            <div><h2>{title}</h2><p>{description}</p></div>
                        </article>
                    ))}
                </section>
                <section id="screenshots" className="container gallery">
                    <h2>Screenshots</h2>
                    <p>Explore Tally with a synthetic demo ledger.</p>
                    <Tabs>
                        <TabList aria-label="Screenshot views" className="gallery-tabs">
                            {screenshots.map((shot) => <Tab key={shot.id} id={shot.id}>{shot.title}</Tab>)}
                        </TabList>
                        {screenshots.map((shot) => (
                            <TabPanel key={shot.id} id={shot.id} className="gallery-panel">
                                <Screenshot shot={shot} />
                            </TabPanel>
                        ))}
                    </Tabs>
                </section>
                <ParserContribution />
            </main>
            <footer className="site-footer">
                <div className="container footer-links">
                    <a className="brand" href="#top">Tally</a>
                    <nav aria-label="Footer">
                        <a href={repository}>GitHub</a>
                        <a href="./docs.html">Documentation</a>
                        <a href={download}>Download</a>
                    </nav>
                </div>
            </footer>
        </>
    );
}

createRoot(document.getElementById("root")!).render(<App />);

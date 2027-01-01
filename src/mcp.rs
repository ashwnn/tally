use crate::analytics::anomalies::detect_anomalies;
use crate::analytics::burn::{compute_burn, BurnWindow};
use crate::analytics::cashflow::compute_cash_flow;
use crate::analytics::networth::compute_net_worth;
use crate::analytics::recurring::detect_recurring;
use crate::analytics::spending::{compute_detailed_spending_analysis, SpendingFilter};
use crate::categorize::in_app_model::InAppMicroModel;
use crate::categorize::local_runtime::global_llama_manager;
use crate::categorize::run_categorization_cascade;
use crate::config::AppConfig;
use crate::db::{Database, TransactionFilter};
use crate::error::Result;
use crate::models::{BalanceSnapshot, CategoryKind, TransactionView};
use chrono::{Duration, Local, NaiveDate};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::Path;

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
pub const MCP_SERVER_NAME: &str = "tally";
pub const MCP_SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_INTERNAL_ERROR: i64 = -32603;
const MCP_RESOURCE_NOT_FOUND: i64 = -32002;

#[derive(Debug, Serialize)]
struct ReviewSampleTxn {
    id: i64,
    txn_date: NaiveDate,
    amount_cents: i64,
    raw_description: String,
    clean_description: String,
    account_label: String,
    confidence: f32,
    review_reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct ReviewQueueGroup {
    merchant_label: String,
    merchant_id: Option<i64>,
    is_unidentified: bool,
    txn_count: usize,
    total_amount_cents: i64,
    abs_total_cents: i64,
    suggested_category_id: Option<i64>,
    suggested_category_name: Option<String>,
    review_reason: String,
    /// Full count of transactions in this group (may exceed `transaction_ids.len()`).
    transaction_count: usize,
    /// Capped at 50 IDs per group.
    transaction_ids: Vec<i64>,
    sample_transactions: Vec<ReviewSampleTxn>,
}

/// Generate a ready-to-paste `mcpServers` JSON snippet for Claude Desktop, Cursor, or Antigravity.
pub fn sample_mcp_client_config(exe_path: &Path, data_dir: Option<&Path>) -> String {
    let mut args: Vec<String> = Vec::new();
    if let Some(dir) = data_dir {
        args.push("--data-dir".to_string());
        args.push(dir.display().to_string());
    }
    args.push("mcp".to_string());

    let snippet = json!({
        "mcpServers": {
            MCP_SERVER_NAME: {
                "command": exe_path.display().to_string(),
                "args": args
            }
        }
    });

    serde_json::to_string_pretty(&snippet).unwrap_or_else(|_| "{}".to_string())
}

/// Build the combined AI backend, local llama.cpp runtime, Ollama config, in-app micro-model,
/// and user learning telemetry JSON used by both MCP and the `ai-status` CLI subcommand.
pub fn ai_and_learning_status_json(db: &Database, config: &AppConfig) -> Result<Value> {
    let llama_status = {
        let mgr_arc = global_llama_manager();
        let mut mgr = mgr_arc.lock().unwrap_or_else(|e| e.into_inner());
        mgr.status(config)
    };

    let learning_examples_count = db.count_learning_examples()?;
    let recent_examples_raw = db.list_learning_examples(20)?;
    let cat_display = db.category_display_map()?;

    let recent_examples: Vec<Value> = recent_examples_raw
        .into_iter()
        .map(|ex| {
            let corrected_category_name = cat_display.get(&ex.corrected_category_id).cloned();
            let predicted_category_name = ex
                .predicted_category_id
                .and_then(|cid| cat_display.get(&cid).cloned());
            json!({
                "id": ex.id,
                "merchant_name": ex.merchant_name,
                "raw_description": ex.raw_description,
                "clean_description": ex.clean_description,
                "amount_cents": ex.amount_cents,
                "predicted_category_id": ex.predicted_category_id,
                "predicted_category_name": predicted_category_name,
                "corrected_category_id": ex.corrected_category_id,
                "corrected_category_name": corrected_category_name,
                "source": ex.source,
                "created_at": ex.created_at,
                "updated_at": ex.updated_at,
            })
        })
        .collect();

    let micro_model_stats = InAppMicroModel::train(db)?.stats();

    Ok(json!({
        "llama_runtime": llama_status,
        "ai_config": {
            "ai_backend": config.ai_backend,
            "ai_backend_label": config.ai_backend.label(),
            "ollama_url": config.ollama_url,
            "ollama_model": config.ollama_model,
            "ollama_embed_model": config.ollama_embed_model,
            "llama_port": config.llama_port,
            "llama_ctx_size": config.llama_ctx_size,
            "llama_gpu_layers": config.llama_gpu_layers,
            "llama_threads": config.llama_threads,
            "auto_start_llama_server": config.auto_start_llama_server,
            "llama_server_path": config.llama_server_path,
            "llama_model_path": config.llama_model_path,
        },
        "learning_examples_count": learning_examples_count,
        "recent_learning_examples": recent_examples,
        "in_app_micro_model": micro_model_stats,
    }))
}

/// Run the JSON-RPC 2.0 MCP server over line-delimited stdin/stdout.
/// All diagnostics go to stderr via `log`; stdout carries strictly JSON-RPC frames.
pub fn run_mcp_stdio_server(db: &Database, config: &AppConfig) -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = stdin.lock();
    let mut writer = stdout.lock();
    run_mcp_io(db, config, reader, &mut writer)
}

/// Process line-delimited JSON-RPC 2.0 MCP messages from `reader` and write responses to `writer`.
pub fn run_mcp_io<R: BufRead, W: Write>(
    db: &Database,
    config: &AppConfig,
    mut reader: R,
    writer: &mut W,
) -> Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        let bytes_read = reader.read_line(&mut line)?;
        if bytes_read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(req) => handle_mcp_request(db, config, &req),
            Err(err) => {
                log::warn!("MCP JSON parse error: {}", err);
                Some(jsonrpc_error(
                    Value::Null,
                    JSONRPC_PARSE_ERROR,
                    format!("Parse error: {}", err),
                ))
            }
        };

        if let Some(resp) = response {
            let serialized = serde_json::to_string(&resp)?;
            writeln!(writer, "{}", serialized)?;
            writer.flush()?;
        }
    }
    Ok(())
}

/// Handle a single parsed JSON-RPC 2.0 MCP request.
/// Returns `None` for notifications (such as `notifications/initialized`) that require no response.
pub fn handle_mcp_request(db: &Database, config: &AppConfig, req: &Value) -> Option<Value> {
    let Some(obj) = req.as_object() else {
        return Some(jsonrpc_error(
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: expected JSON object".to_string(),
        ));
    };

    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Some(jsonrpc_error(
            id.unwrap_or(Value::Null),
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: missing string 'method'".to_string(),
        ));
    };

    // Notifications carry no `id` and expect no response.
    if method == "notifications/initialized"
        || (id.is_none() && method.starts_with("notifications/"))
    {
        return None;
    }
    let Some(req_id) = id else {
        // Per JSON-RPC 2.0, any message without an `id` is a notification.
        return None;
    };

    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => Some(jsonrpc_ok(
            req_id,
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": MCP_SERVER_NAME,
                    "version": MCP_SERVER_VERSION
                }
            }),
        )),

        "ping" => Some(jsonrpc_ok(req_id, json!({}))),

        "tools/list" => Some(jsonrpc_ok(req_id, json!({ "tools": tool_definitions() }))),

        "tools/call" => {
            let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_error(
                    req_id,
                    JSONRPC_INVALID_PARAMS,
                    "Missing required parameter 'name'".to_string(),
                ));
            };
            let args = match params.get("arguments") {
                Some(Value::Object(_)) => params.get("arguments").unwrap().clone(),
                Some(Value::Null) | None => json!({}),
                Some(_) => {
                    return Some(jsonrpc_ok(
                        req_id,
                        tool_error_result("Invalid 'arguments': expected a JSON object"),
                    ));
                }
            };

            let result_payload = match call_tool(db, config, tool_name, &args) {
                Ok(val) => {
                    let pretty =
                        serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                    json!({
                        "content": [{ "type": "text", "text": pretty }],
                        "isError": false
                    })
                }
                Err(msg) => tool_error_result(&msg),
            };
            Some(jsonrpc_ok(req_id, result_payload))
        }

        "resources/list" => Some(jsonrpc_ok(
            req_id,
            json!({ "resources": resource_definitions() }),
        )),

        "resources/read" => {
            let Some(uri) = params.get("uri").and_then(Value::as_str) else {
                return Some(jsonrpc_error(
                    req_id,
                    JSONRPC_INVALID_PARAMS,
                    "Missing required parameter 'uri'".to_string(),
                ));
            };
            match read_resource(db, config, uri) {
                Ok(Some(val)) => {
                    let pretty =
                        serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                    Some(jsonrpc_ok(
                        req_id,
                        json!({
                            "contents": [{
                                "uri": uri,
                                "mimeType": "application/json",
                                "text": pretty
                            }]
                        }),
                    ))
                }
                Ok(None) => Some(jsonrpc_error(
                    req_id,
                    MCP_RESOURCE_NOT_FOUND,
                    format!("Unknown resource URI: {}", uri),
                )),
                Err(err) => Some(jsonrpc_error(
                    req_id,
                    JSONRPC_INTERNAL_ERROR,
                    format!("Failed to read resource '{}': {}", uri, err),
                )),
            }
        }

        other => Some(jsonrpc_error(
            req_id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("Method not found: {}", other),
        )),
    }
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i64, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn tool_error_result(message: &str) -> Value {
    let code = if message.starts_with("Unknown tool") {
        "unknown_tool"
    } else if message.starts_with("Invalid") {
        "invalid_arguments"
    } else {
        "tool_failed"
    };
    json!({
        "content": [{ "type": "text", "text": message }],
        "_meta":{"tally/errorCode":code},
        "isError": true
    })
}

// -----------------------------------------------------------------------------
// Tool Definitions & Dispatch
// -----------------------------------------------------------------------------

fn tool_definitions() -> Value {
    let mut definitions = json!([
        {
            "name": "get_spending_summary",
            "description": "Compute comprehensive spending analysis (categories, merchants, monthly trend, weekday distribution, account breakdown, essential vs discretionary split, and previous-window comparison).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "start_date": { "type": "string", "description": "Inclusive start date in YYYY-MM-DD format." },
                    "end_date": { "type": "string", "description": "Inclusive end date in YYYY-MM-DD format. Defaults to latest ledger transaction date or today." },
                    "days": { "type": "integer", "minimum": 1, "maximum": 3650, "default": 90, "description": "Window size in days when start_date is omitted (default 90)." },
                    "account_id": { "type": "integer", "description": "Optional account ID to filter spending." },
                    "kind": { "type": "string", "enum": ["essential", "discretionary"], "description": "Optional category kind filter." },
                    "exclude_one_offs": { "type": "boolean", "default": false, "description": "Exclude transactions marked as one-off." }
                }
            }
        },
        {
            "name": "query_transactions",
            "description": "Query transactions from the local SQLite ledger with optional search, date range, account, category, transfer exclusion, and review-queue filters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "search": { "type": "string", "description": "Case-insensitive substring match against description, merchant, or notes." },
                    "account_id": { "type": "integer", "description": "Filter by account ID." },
                    "category_id": { "type": "integer", "description": "Filter by category ID (also matches split legs)." },
                    "start_date": { "type": "string", "description": "Inclusive start date in YYYY-MM-DD format." },
                    "end_date": { "type": "string", "description": "Inclusive end date in YYYY-MM-DD format." },
                    "only_needs_review": { "type": "boolean", "default": false, "description": "Only return transactions flagged for review." },
                    "exclude_transfers": { "type": "boolean", "default": false, "description": "Exclude linked transfers and transfer categories." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 50, "description": "Maximum number of transactions to return (default 50, max 500)." }
                }
            }
        },
        {
            "name": "list_accounts",
            "description": "List all bank/card accounts with their latest balance snapshots, plus tracked manual assets/liabilities.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "list_categories",
            "description": "List all spending, income, transfer, and savings categories along with their full hierarchical display paths.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "get_burn_and_cashflow",
            "description": "Compute monthly burn rates (gross, essential, trimmed median/mean, YoY delta) and cash flow / savings rate / emergency runway.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "months": { "type": "integer", "minimum": 1, "maximum": 120, "default": 12, "description": "Trailing window length in months (default 12)." },
                    "outlier_threshold_cents": { "type": "integer", "minimum": 0, "description": "Single-transaction outlier threshold in cents for trimmed burn." }
                }
            }
        },
        {
            "name": "get_net_worth",
            "description": "Compute current assets, liabilities, liquid assets, net worth, and historical monthly net worth series.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "get_recurring_and_anomalies",
            "description": "Detect recurring subscription/bill cadences and transaction anomalies (merchant spikes, large new merchants, possible duplicates).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "anomaly_threshold_cents": { "type": "integer", "minimum": 0, "default": 20000, "description": "Threshold in cents for flagging large new merchants (default 20000 = $200)." }
                }
            }
        },
        {
            "name": "get_review_queue",
            "description": "Return transactions needing review grouped by merchant/description, with unidentified groups marked and sorted with the most repeated identified groups first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 50, "description": "Maximum number of merchant groups to return (default 50)." },
                    "hide_unidentified": { "type": "boolean", "default": false, "description": "Hide generic/unidentified merchant groups when true." }
                }
            }
        },
        {
            "name": "classify_transaction",
            "description": "Assign a category (by numeric ID or path such as 'Food > Restaurants') to a transaction, teaching merchant memory and LLM/micro-model learning examples. Optionally applies to all transactions for the same merchant and creates a reusable rule.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "transaction_id": { "type": "integer", "description": "ID of the transaction to classify." },
                    "category": {
                        "oneOf": [
                            { "type": "integer" },
                            { "type": "string" }
                        ],
                        "description": "Target category numeric ID or display path (e.g. 'Food > Restaurants' or 'Restaurants')."
                    },
                    "apply_to_merchant": { "type": "boolean", "default": false, "description": "If true and the transaction has a merchant_id, apply to all past transactions for that merchant and save a merchant rule." }
                },
                "required": ["transaction_id", "category"]
            }
        },
        {
            "name": "run_categorization",
            "description": "Run the local categorization cascade (rules -> merchant memory -> fuzzy keywords -> embeddings -> local LLM -> in-app micro-model) on uncategorized transactions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "use_llm": { "type": "boolean", "default": true, "description": "Allow local LLM (managed llama.cpp or Ollama) in addition to deterministic rules and in-app micro-model." }
                }
            }
        },
        {
            "name": "get_ai_and_learning_status",
            "description": "Inspect local AI backend configuration, managed llama.cpp runtime & discovered GGUF models, in-app micro-model training stats, and learned user classification examples.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }
    ]);
    for (name,description) in [
        ("list_statements","Imported periods, account IDs, reconciliation at import and current transaction counts. No file paths."),
        ("list_transfers","Transfer and card payment entries, newest first. Match by group_id; other_entry_id is null for single entries. Amounts are signed cents."),
        ("list_purchase_reviews","Purchases over $50 with pending, impulse or justified status. Excludes transfers. No private reason text."),
        ("get_budget_status","Month-to-date budget usage and projections through the latest transaction, plus up to five suggested limits. Amounts in cents."),
        ("get_goal_progress","Saved goal projections, monthly savings gaps and emergency fund coverage as of today. Amounts in cents."),
    ]{
        definitions.as_array_mut().expect("tool array").push(json!({
            "name":name,"description":description,"annotations":{"readOnlyHint":true},
            "inputSchema":{"type":"object","additionalProperties":false,"properties":{
                "limit":{"type":"integer","minimum":1,"maximum":100,"default":25},
                "offset":{"type":"integer","minimum":0,"default":0,"description":"Use next_offset from the previous page."}
            }}
        }));
    }
    definitions
}

fn call_tool(
    db: &Database,
    config: &AppConfig,
    tool_name: &str,
    args: &Value,
) -> std::result::Result<Value, String> {
    match tool_name {
        "get_spending_summary" => tool_get_spending_summary(db, args),
        "query_transactions" => tool_query_transactions(db, args),
        "list_accounts" => tool_list_accounts(db),
        "list_categories" => tool_list_categories(db),
        "get_burn_and_cashflow" => tool_get_burn_and_cashflow(db, config, args),
        "get_net_worth" => tool_get_net_worth(db),
        "get_recurring_and_anomalies" => tool_get_recurring_and_anomalies(db, args),
        "get_review_queue" => tool_get_review_queue(db, args),
        "list_statements"
        | "list_transfers"
        | "list_purchase_reviews"
        | "get_budget_status"
        | "get_goal_progress" => {
            let page = Page::parse(args)?;
            read_page(db, config, tool_name, page).map_err(|e| e.to_string())
        }
        "classify_transaction" => tool_classify_transaction(db, args),
        "run_categorization" => tool_run_categorization(db, config, args),
        "get_ai_and_learning_status" => {
            ai_and_learning_status_json(db, config).map_err(|e| e.to_string())
        }
        other => Err(format!("Unknown tool: {}", other)),
    }
}

struct Page {
    limit: usize,
    offset: usize,
}

impl Page {
    fn parse(args: &Value) -> std::result::Result<Self, String> {
        let mut page = Self {
            limit: 25,
            offset: 0,
        };
        for (key, value) in args.as_object().ok_or("Invalid arguments")? {
            let n = value
                .as_i64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| format!("Invalid '{key}': expected non-negative integer"))?;
            match key.as_str() {
                "limit" if (1..=100).contains(&n) => page.limit = n,
                "offset" => page.offset = n,
                _ => {
                    return Err(
                        "Invalid arguments: use limit (1–100) and offset (0 or more)".into(),
                    )
                }
            }
        }
        Ok(page)
    }

    fn collect(&self, items: impl Iterator<Item = Value>) -> Value {
        self.finish(items.skip(self.offset).take(self.limit + 1).collect())
    }

    fn finish(&self, mut items: Vec<Value>) -> Value {
        let next = (items.len() > self.limit).then(|| self.offset + self.limit);
        items.truncate(self.limit);
        json!({"items":items,"next_offset":next})
    }
}

fn read_page(db: &Database, config: &AppConfig, name: &str, page: Page) -> Result<Value> {
    use crate::analytics::insights::{compute_budget_status, suggest_budgets};
    use crate::db::purchases::PurchaseReason;
    match name{
        "list_statements"=>{
            let mut stmt=db.conn().prepare(
                "SELECT s.id,s.account_id,s.period_start,s.period_end,s.reconciled,count(st.transaction_id)
                 FROM statements s LEFT JOIN statement_transactions st ON st.statement_id=s.id
                 GROUP BY s.id ORDER BY s.period_end DESC,s.id DESC LIMIT ?1 OFFSET ?2")?;
            let rows=stmt.query_map([(page.limit+1) as i64,page.offset as i64],|r|Ok(json!({
                "statement_id":r.get::<_,i64>(0)?,"account_id":r.get::<_,i64>(1)?,
                "start_date":r.get::<_,String>(2)?,"end_date":r.get::<_,String>(3)?,
                "reconciled_at_import":r.get::<_,bool>(4)?,"transaction_count":r.get::<_,i64>(5)?
            })))?;
            Ok(page.finish(rows.collect::<rusqlite::Result<_>>()?))
        }
        "list_transfers"=>{
            let mut stmt=db.conn().prepare(
                "SELECT t.id,t.account_id,t.txn_date,t.amount_cents,t.transfer_group_id,
                        (SELECT min(p.id) FROM transactions p WHERE p.transfer_group_id=t.transfer_group_id AND p.id!=t.id)
                 FROM transactions t LEFT JOIN categories c ON c.id=t.category_id
                 WHERE t.transfer_group_id IS NOT NULL OR c.kind='transfer'
                 ORDER BY t.txn_date DESC,t.id DESC LIMIT ?1 OFFSET ?2")?;
            let rows=stmt.query_map([(page.limit+1) as i64,page.offset as i64],|r|Ok(json!({
                "transaction_id":r.get::<_,i64>(0)?,"account_id":r.get::<_,i64>(1)?,
                "date":r.get::<_,String>(2)?,"amount_cents":r.get::<_,i64>(3)?,
                "group_id":r.get::<_,Option<String>>(4)?,"other_entry_id":r.get::<_,Option<i64>>(5)?
            })))?;
            Ok(page.finish(rows.collect::<rusqlite::Result<_>>()?))
        }
        "list_purchase_reviews"=>Ok(page.collect(db.purchases_over_50()?.into_iter().map(|p|{
            let status=match p.reason{None=>"pending",Some(PurchaseReason::Impulse)=>"impulse",Some(PurchaseReason::Justified(_))=>"justified"};
            json!({"transaction_id":p.id,"date":p.date,"merchant":p.merchant,"spent_cents":p.spent_cents,"status":status,"needs_category":p.needs_category})
        }))),
        "get_budget_status"=>{
            let as_of=latest_ledger_date_or_today(db);
            let mut data=page.collect(compute_budget_status(db,as_of,None,false)?.into_iter().map(|s|json!(s)));
            data["as_of"]=json!(as_of);
            data["suggestions"]=json!(suggest_budgets(db,as_of,5)?);
            Ok(data)
        }
        "get_goal_progress"=>{
            let today=Local::now().date_naive();
            let nw=compute_net_worth(db)?;
            let essential=compute_burn(db,&BurnWindow::default())?.essential_monthly_cents;
            let savings=compute_cash_flow(db,essential)?.trailing_12m_avg_monthly_savings_cents;
            let months=config.emergency_fund_months.unwrap_or(3).clamp(1,12);
            let mut data=page.collect(db.list_goals()?.into_iter().map(|mut g|{
                g.monthly_contribution_cents=savings;
                let p=crate::advisor::projection::project_goal(&g,nw.current_net_worth_cents,savings,today);
                json!({"goal_id":g.id,"name":g.name,"target_cents":p.target_cents,"target_date":p.target_date,
                    "required_monthly_cents":p.required_monthly_pmt_cents,"monthly_gap_cents":p.monthly_gap_cents,
                    "assumed_monthly_cents":p.current_monthly_savings_cents,"on_track":p.on_track})
            }));
            data["as_of"]=json!(today);
            data["net_worth_cents"]=json!(nw.current_net_worth_cents);
            data["trailing_monthly_savings_cents"]=json!(savings);
            data["emergency_fund"]=json!({"target_months":months,"liquid_cents":nw.liquid_assets_cents,
                "target_cents":essential*i64::from(months),"covered_months":(essential>0).then(||nw.liquid_assets_cents as f64/essential as f64)});
            Ok(data)
        }
        _=>Err(crate::error::FinanceError::Validation("Unknown tool".into())),
    }
}

fn parse_optional_date(args: &Value, key: &str) -> std::result::Result<Option<NaiveDate>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
                .map(Some)
                .map_err(|_| format!("Invalid '{}' date '{}': expected YYYY-MM-DD", key, trimmed))
        }
        Some(_) => Err(format!("Invalid '{}': expected YYYY-MM-DD string", key)),
    }
}

fn parse_optional_i64(args: &Value, key: &str) -> std::result::Result<Option<i64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| format!("Invalid '{}': expected integer", key)),
    }
}

fn parse_optional_usize(args: &Value, key: &str) -> std::result::Result<Option<usize>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("Invalid '{}': expected non-negative integer", key)),
    }
}

fn parse_optional_bool(args: &Value, key: &str) -> std::result::Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("Invalid '{}': expected boolean", key)),
    }
}

fn latest_ledger_date_or_today(db: &Database) -> NaiveDate {
    db.conn()
        .query_row("SELECT MAX(txn_date) FROM transactions", [], |r| {
            r.get::<_, Option<String>>(0)
        })
        .ok()
        .flatten()
        .and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok())
        .unwrap_or_else(|| Local::now().date_naive())
}

fn tool_get_spending_summary(db: &Database, args: &Value) -> std::result::Result<Value, String> {
    let start_opt = parse_optional_date(args, "start_date")?;
    let end_opt = parse_optional_date(args, "end_date")?;
    let days = parse_optional_i64(args, "days")?.unwrap_or(90);
    if days <= 0 || days > 3650 {
        return Err("Invalid 'days': must be between 1 and 3650".to_string());
    }
    let account_id = parse_optional_i64(args, "account_id")?;
    let exclude_one_offs = parse_optional_bool(args, "exclude_one_offs")?.unwrap_or(false);

    let kind_filter = match args.get("kind") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "" => None,
            "essential" => Some(CategoryKind::Essential),
            "discretionary" => Some(CategoryKind::Discretionary),
            other => {
                return Err(format!(
                    "Invalid 'kind' '{}': expected 'essential' or 'discretionary'",
                    other
                ));
            }
        },
        Some(_) => {
            return Err("Invalid 'kind': expected 'essential' or 'discretionary'".to_string());
        }
    };

    let span = Duration::days(days - 1);
    let out_of_range = || "Invalid date range: dates are out of the supported range".to_string();
    let (start_date, end_date) = match (start_opt, end_opt) {
        (Some(s), Some(e)) => (s, e),
        (None, Some(e)) => (e.checked_sub_signed(span).ok_or_else(out_of_range)?, e),
        (Some(s), None) => {
            let anchor = latest_ledger_date_or_today(db);
            let e = if anchor >= s {
                anchor
            } else {
                s.checked_add_signed(span).ok_or_else(out_of_range)?
            };
            (s, e)
        }
        (None, None) => {
            let e = latest_ledger_date_or_today(db);
            (e.checked_sub_signed(span).ok_or_else(out_of_range)?, e)
        }
    };

    if end_date < start_date {
        return Err(format!(
            "Invalid date range: end_date ({}) is before start_date ({})",
            end_date, start_date
        ));
    }

    let filter = SpendingFilter {
        start_date,
        end_date,
        account_id,
        kind_filter,
        exclude_one_offs,
    };

    let analysis = compute_detailed_spending_analysis(db, &filter).map_err(|e| e.to_string())?;
    let mut payload = serde_json::to_value(&analysis).map_err(|e| e.to_string())?;
    use crate::analytics::spending::per_days;
    payload["previous_daily_avg_cents"] = json!(per_days(
        analysis.breakdown.prev_total_spend_cents,
        analysis.cumulative_previous.len(),
        1
    ));
    if let Some(rows) = payload["breakdown"]["merchants"].as_array_mut() {
        for (row, m) in rows.iter_mut().zip(&analysis.breakdown.merchants) {
            row["pace_30d_cents"] = json!(per_days(
                m.spend_cents,
                analysis.cumulative_current.len(),
                30
            ));
            row["previous_pace_30d_cents"] = json!(per_days(
                m.prev_window_spend_cents,
                analysis.cumulative_previous.len(),
                30
            ));
        }
    }
    Ok(payload)
}

fn tool_query_transactions(db: &Database, args: &Value) -> std::result::Result<Value, String> {
    let search = match args.get("search") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err("Invalid 'search': expected string".to_string()),
    };
    let account_id = parse_optional_i64(args, "account_id")?;
    let category_id = parse_optional_i64(args, "category_id")?;
    let start_date = parse_optional_date(args, "start_date")?;
    let end_date = parse_optional_date(args, "end_date")?;
    let only_needs_review = parse_optional_bool(args, "only_needs_review")?.unwrap_or(false);
    let exclude_transfers = parse_optional_bool(args, "exclude_transfers")?.unwrap_or(false);
    let limit = parse_optional_usize(args, "limit")?
        .unwrap_or(50)
        .clamp(1, 500);

    let filter = TransactionFilter {
        search,
        account_id,
        category_id,
        start_date,
        end_date,
        only_needs_review,
        exclude_transfers,
        limit: Some(limit),
        ..Default::default()
    };

    let txns = db.query_transactions(&filter).map_err(|e| e.to_string())?;
    Ok(json!({
        "count": txns.len(),
        "limit": limit,
        "transactions": txns
    }))
}

fn tool_list_accounts(db: &Database) -> std::result::Result<Value, String> {
    let accounts = db.list_accounts().map_err(|e| e.to_string())?;
    let manual_assets = db.list_manual_assets().map_err(|e| e.to_string())?;
    let snapshots = db.list_balance_snapshots().map_err(|e| e.to_string())?;

    let mut latest_by_account: HashMap<i64, BalanceSnapshot> = HashMap::new();
    let mut latest_by_manual: HashMap<i64, BalanceSnapshot> = HashMap::new();
    for snap in snapshots {
        if let Some(aid) = snap.account_id {
            latest_by_account.insert(aid, snap);
        } else if let Some(mid) = snap.manual_asset_id {
            latest_by_manual.insert(mid, snap);
        }
    }

    let account_entries: Vec<Value> = accounts
        .into_iter()
        .map(|acc| {
            let latest = latest_by_account.get(&acc.id);
            json!({
                "id": acc.id,
                "institution": acc.institution,
                "account_type": acc.account_type,
                "last4": acc.last4,
                "nickname": acc.nickname,
                "currency": acc.currency,
                "is_asset": acc.is_asset,
                "latest_snapshot": latest
            })
        })
        .collect();

    let manual_entries: Vec<Value> = manual_assets
        .into_iter()
        .map(|ma| {
            let latest = latest_by_manual.get(&ma.id);
            json!({
                "id": ma.id,
                "name": ma.name,
                "kind": ma.kind,
                "is_liability": ma.is_liability,
                "currency": ma.currency,
                "notes": ma.notes,
                "latest_snapshot": latest
            })
        })
        .collect();

    Ok(json!({
        "accounts": account_entries,
        "manual_assets": manual_entries
    }))
}

fn tool_list_categories(db: &Database) -> std::result::Result<Value, String> {
    let categories = db.list_categories().map_err(|e| e.to_string())?;
    let display_map = db.category_display_map().map_err(|e| e.to_string())?;

    let items: Vec<Value> = categories
        .into_iter()
        .map(|c| {
            let display_path = display_map
                .get(&c.id)
                .cloned()
                .unwrap_or_else(|| c.name.clone());
            json!({
                "id": c.id,
                "parent_id": c.parent_id,
                "name": c.name,
                "display_path": display_path,
                "kind": c.kind
            })
        })
        .collect();

    Ok(json!({
        "count": items.len(),
        "categories": items
    }))
}

fn tool_get_burn_and_cashflow(
    db: &Database,
    config: &AppConfig,
    args: &Value,
) -> std::result::Result<Value, String> {
    let months = parse_optional_usize(args, "months")?.unwrap_or(12);
    if !(1..=120).contains(&months) {
        return Err("Invalid 'months': must be between 1 and 120".to_string());
    }
    let outlier_threshold_cents = parse_optional_i64(args, "outlier_threshold_cents")?
        .unwrap_or(config.outlier_threshold_cents);
    if outlier_threshold_cents < 0 {
        return Err("Invalid 'outlier_threshold_cents': must be non-negative".to_string());
    }

    let burn = compute_burn(
        db,
        &BurnWindow {
            months,
            excluded_category_ids: Vec::new(),
            outlier_threshold_cents,
        },
    )
    .map_err(|e| e.to_string())?;
    let cash_flow =
        compute_cash_flow(db, burn.essential_monthly_cents).map_err(|e| e.to_string())?;

    Ok(json!({
        "burn": burn,
        "cash_flow": cash_flow
    }))
}

fn tool_get_net_worth(db: &Database) -> std::result::Result<Value, String> {
    let nw = compute_net_worth(db).map_err(|e| e.to_string())?;
    serde_json::to_value(&nw).map_err(|e| e.to_string())
}

fn tool_get_recurring_and_anomalies(
    db: &Database,
    args: &Value,
) -> std::result::Result<Value, String> {
    let anomaly_threshold_cents =
        parse_optional_i64(args, "anomaly_threshold_cents")?.unwrap_or(20_000);
    if anomaly_threshold_cents < 0 {
        return Err("Invalid 'anomaly_threshold_cents': must be non-negative".to_string());
    }

    let recurring = detect_recurring(db).map_err(|e| e.to_string())?;
    let anomalies = detect_anomalies(db, anomaly_threshold_cents).map_err(|e| e.to_string())?;

    Ok(json!({
        "anomaly_threshold_cents": anomaly_threshold_cents,
        "recurring": recurring,
        "anomalies": anomalies
    }))
}

fn is_unidentified_merchant_label(label: &str) -> bool {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return true;
    }
    let alpha_count = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    if alpha_count < 3 {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    const GENERIC_LABELS: &[&str] = &[
        "unknown",
        "unknown merchant",
        "unidentified",
        "uncategorized",
        "n/a",
        "misc",
        "miscellaneous",
        "purchase",
        "pos purchase",
        "interac purchase",
        "interac pos purchase",
        "debit card purchase",
        "contactless purchase",
        "payment",
        "bill payment",
        "online payment",
        "online banking payment",
        "misc payment",
        "deposit",
        "withdrawal",
        "cash withdrawal",
        "atm withdrawal",
        "transfer",
        "online transfer",
        "e-transfer",
        "interac e-transfer",
        "cheque",
        "check",
        "debit",
        "credit",
        "pos",
        "eft",
        "electronic funds transfer",
        "pre-authorized debit",
    ];
    if GENERIC_LABELS.contains(&lower.as_str()) {
        return true;
    }

    const GENERIC_PREFIXES: &[&str] = &[
        "unknown ",
        "unidentified ",
        "cheque ",
        "cheque#",
        "check #",
        "atm withdrawal ",
        "interac e-transfer ",
        "e-transfer ",
        "pos purchase ",
        "misc payment ",
    ];
    GENERIC_PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn tool_get_review_queue(db: &Database, args: &Value) -> std::result::Result<Value, String> {
    let limit = parse_optional_usize(args, "limit")?
        .unwrap_or(50)
        .clamp(1, 500);
    let hide_unidentified = parse_optional_bool(args, "hide_unidentified")?.unwrap_or(false);

    let review_txns = db
        .query_transactions(&TransactionFilter {
            only_needs_review: true,
            ..Default::default()
        })
        .map_err(|e| e.to_string())?;
    let total_review_transactions = review_txns.len();

    let mut grouped: HashMap<String, (String, Vec<TransactionView>)> = HashMap::new();
    for tv in review_txns {
        let label = tv
            .merchant_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let c = tv.txn.clean_description.trim();
                if c.is_empty() {
                    None
                } else {
                    Some(c)
                }
            })
            .or_else(|| {
                let r = tv.txn.raw_description.trim();
                if r.is_empty() {
                    None
                } else {
                    Some(r)
                }
            })
            .unwrap_or("Unidentified")
            .to_string();

        let key = match tv.txn.merchant_id {
            Some(mid) => format!("m:{}", mid),
            None => format!("d:{}", label.to_ascii_lowercase()),
        };

        let entry = grouped.entry(key).or_insert_with(|| (label, Vec::new()));
        entry.1.push(tv);
    }

    let mut groups: Vec<ReviewQueueGroup> = grouped
        .into_values()
        .map(|(merchant_label, items)| {
            let merchant_id = items.iter().find_map(|i| i.txn.merchant_id);
            let is_unidentified = is_unidentified_merchant_label(&merchant_label);
            let txn_count = items.len();
            let total_amount_cents: i64 = items.iter().map(|i| i.txn.amount_cents).sum();
            let abs_total_cents = total_amount_cents.abs();
            let suggested_category_id = items.iter().find_map(|i| i.txn.category_id);
            let suggested_category_name = items.iter().find_map(|i| i.category_name.clone());
            let review_reason = items
                .iter()
                .find_map(|i| i.txn.review_reason.clone())
                .unwrap_or_else(|| "Low confidence or uncategorized".to_string());
            const MAX_GROUP_IDS: usize = 50;
            let transaction_ids: Vec<i64> =
                items.iter().take(MAX_GROUP_IDS).map(|i| i.txn.id).collect();
            let sample_transactions: Vec<ReviewSampleTxn> = items
                .iter()
                .take(5)
                .map(|i| ReviewSampleTxn {
                    id: i.txn.id,
                    txn_date: i.txn.txn_date,
                    amount_cents: i.txn.amount_cents,
                    raw_description: i.txn.raw_description.clone(),
                    clean_description: i.txn.clean_description.clone(),
                    account_label: i.account_label.clone(),
                    confidence: i.txn.confidence,
                    review_reason: i.txn.review_reason.clone(),
                })
                .collect();

            ReviewQueueGroup {
                merchant_label,
                merchant_id,
                is_unidentified,
                txn_count,
                total_amount_cents,
                abs_total_cents,
                suggested_category_id,
                suggested_category_name,
                review_reason,
                transaction_count: txn_count,
                transaction_ids,
                sample_transactions,
            }
        })
        .collect();

    let total_groups = groups.len();
    let unidentified_group_count = groups.iter().filter(|g| g.is_unidentified).count();

    if hide_unidentified {
        groups.retain(|g| !g.is_unidentified);
    }

    // Sort: identified groups first, then most repeated (count DESC), then largest absolute total DESC.
    groups.sort_by(|a, b| {
        a.is_unidentified
            .cmp(&b.is_unidentified)
            .then_with(|| b.txn_count.cmp(&a.txn_count))
            .then_with(|| b.abs_total_cents.cmp(&a.abs_total_cents))
            .then_with(|| a.merchant_label.cmp(&b.merchant_label))
    });

    groups.truncate(limit);

    Ok(json!({
        "total_review_transactions": total_review_transactions,
        "total_groups": total_groups,
        "unidentified_group_count": unidentified_group_count,
        "returned_groups": groups.len(),
        "groups": groups
    }))
}

fn resolve_category_arg(
    db: &Database,
    raw_cat: &Value,
) -> std::result::Result<(i64, String), String> {
    let categories = db.list_categories().map_err(|e| e.to_string())?;
    let display_map = db.category_display_map().map_err(|e| e.to_string())?;

    if let Some(cid) = raw_cat.as_i64() {
        if let Some(cat) = categories.into_iter().find(|c| c.id == cid) {
            let label = display_map
                .get(&cat.id)
                .cloned()
                .unwrap_or_else(|| cat.name.clone());
            return Ok((cat.id, label));
        }
        return Err(format!(
            "Category ID {} not found. Call list_categories to inspect valid categories.",
            cid
        ));
    }

    if let Some(s) = raw_cat.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("Parameter 'category' cannot be empty".to_string());
        }
        if let Ok(cid) = trimmed.parse::<i64>() {
            if let Some(cat) = categories.iter().find(|c| c.id == cid) {
                let label = display_map
                    .get(&cat.id)
                    .cloned()
                    .unwrap_or_else(|| cat.name.clone());
                return Ok((cat.id, label));
            }
        }
        if let Some(cat) = db
            .find_category_by_path(trimmed)
            .map_err(|e| e.to_string())?
        {
            let label = display_map
                .get(&cat.id)
                .cloned()
                .unwrap_or_else(|| cat.name.clone());
            return Ok((cat.id, label));
        }
        return Err(format!(
            "Category '{}' not found. Call list_categories to inspect valid category IDs and paths.",
            trimmed
        ));
    }

    Err("Invalid 'category': expected integer category ID or string category path".to_string())
}

fn tool_classify_transaction(db: &Database, args: &Value) -> std::result::Result<Value, String> {
    let txn_id = parse_optional_i64(args, "transaction_id")?
        .ok_or_else(|| "Missing required integer parameter 'transaction_id'".to_string())?;
    let raw_category = args
        .get("category")
        .ok_or_else(|| "Missing required parameter 'category'".to_string())?;
    let apply_to_merchant = parse_optional_bool(args, "apply_to_merchant")?.unwrap_or(false);

    let txn = db
        .get_transaction(txn_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Transaction {} not found", txn_id))?;

    let (category_id, category_name) = resolve_category_arg(db, raw_category)?;

    let (applied_to_merchant, updated_transactions) = if apply_to_merchant {
        if let Some(mid) = txn.merchant_id {
            let updated = db
                .apply_merchant_category_to_all(mid, category_id, true)
                .map_err(|e| e.to_string())?;
            (true, updated)
        } else {
            db.record_user_classification(txn_id, Some(category_id), "mcp")
                .map_err(|e| e.to_string())?;
            (false, 1)
        }
    } else {
        db.record_user_classification(txn_id, Some(category_id), "mcp")
            .map_err(|e| e.to_string())?;
        (false, 1)
    };

    let learning_examples_total = db.count_learning_examples().map_err(|e| e.to_string())?;

    Ok(json!({
        "transaction_id": txn_id,
        "category_id": category_id,
        "category_name": category_name,
        "merchant_id": txn.merchant_id,
        "applied_to_merchant": applied_to_merchant,
        "updated_transactions": updated_transactions,
        "learning_examples_total": learning_examples_total
    }))
}

fn tool_run_categorization(
    db: &Database,
    config: &AppConfig,
    args: &Value,
) -> std::result::Result<Value, String> {
    let use_llm = parse_optional_bool(args, "use_llm")?.unwrap_or(true);
    let stats = run_categorization_cascade(db, config, None, use_llm).map_err(|e| e.to_string())?;
    serde_json::to_value(&stats).map_err(|e| e.to_string())
}

// -----------------------------------------------------------------------------
// Resource Definitions & Readers
// -----------------------------------------------------------------------------

fn resource_definitions() -> Value {
    json!([
        {
            "uri": "finance://summary/overview",
            "name": "Financial Overview",
            "description": "Combined overview of net worth, trailing 12-month burn rate, cash flow & runway, review queue count, and AI/learning status.",
            "mimeType": "application/json"
        },
        {
            "uri": "finance://accounts",
            "name": "Accounts & Latest Balances",
            "description": "All connected bank/card accounts with their latest balance snapshots and tracked manual assets/liabilities.",
            "mimeType": "application/json"
        },
        {
            "uri": "finance://categories",
            "name": "Category Tree",
            "description": "Complete category hierarchy with display paths and essential/discretionary/income/transfer/savings kinds.",
            "mimeType": "application/json"
        },
        {
            "uri": "finance://learning/examples",
            "name": "Learned Classification Examples",
            "description": "User classification corrections and confirmations persisted for few-shot LLM prompting and in-app micro-model training.",
            "mimeType": "application/json"
        }
    ])
}

fn read_resource(
    db: &Database,
    config: &AppConfig,
    uri: &str,
) -> std::result::Result<Option<Value>, String> {
    match uri {
        "finance://summary/overview" => {
            let net_worth = compute_net_worth(db).map_err(|e| e.to_string())?;
            let burn = compute_burn(
                db,
                &BurnWindow {
                    months: 12,
                    excluded_category_ids: Vec::new(),
                    outlier_threshold_cents: config.outlier_threshold_cents,
                },
            )
            .map_err(|e| e.to_string())?;
            let cash_flow =
                compute_cash_flow(db, burn.essential_monthly_cents).map_err(|e| e.to_string())?;
            let review_queue_count = db
                .query_transactions(&TransactionFilter {
                    only_needs_review: true,
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?
                .len();
            let ai_status = ai_and_learning_status_json(db, config).map_err(|e| e.to_string())?;

            Ok(Some(json!({
                "net_worth": net_worth,
                "burn": burn,
                "cash_flow": cash_flow,
                "review_queue_count": review_queue_count,
                "ai_and_learning": ai_status
            })))
        }
        "finance://accounts" => tool_list_accounts(db).map(Some),
        "finance://categories" => tool_list_categories(db).map(Some),
        "finance://learning/examples" => {
            let total = db.count_learning_examples().map_err(|e| e.to_string())?;
            let examples = db.list_learning_examples(500).map_err(|e| e.to_string())?;
            let cat_display = db.category_display_map().map_err(|e| e.to_string())?;
            let enriched: Vec<Value> = examples
                .into_iter()
                .map(|ex| {
                    json!({
                        "id": ex.id,
                        "merchant_name": ex.merchant_name,
                        "raw_description": ex.raw_description,
                        "clean_description": ex.clean_description,
                        "amount_cents": ex.amount_cents,
                        "predicted_category_id": ex.predicted_category_id,
                        "predicted_category_name": ex.predicted_category_id.and_then(|cid| cat_display.get(&cid).cloned()),
                        "corrected_category_id": ex.corrected_category_id,
                        "corrected_category_name": cat_display.get(&ex.corrected_category_id).cloned(),
                        "source": ex.source,
                        "created_at": ex.created_at,
                        "updated_at": ex.updated_at,
                    })
                })
                .collect();
            Ok(Some(json!({
                "count": total,
                "examples": enriched
            })))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTransaction;
    use crate::models::{AccountType, CategorySource};
    use std::io::Cursor;

    fn setup_test_env() -> (Database, AppConfig, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = AppConfig::from_data_dir(tmp.path().join("data"));
        cfg.ensure_dirs().unwrap();
        let db = Database::open_in_memory().unwrap();
        (db, cfg, tmp)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_txn(
        db: &Database,
        account_id: i64,
        date: &str,
        amount_cents: i64,
        raw: &str,
        clean: &str,
        merchant_id: Option<i64>,
        category_id: Option<i64>,
        source: CategorySource,
        needs_review: bool,
        review_reason: Option<&str>,
        fp: &str,
    ) -> i64 {
        let id = db
            .insert_transaction_dedup(&NewTransaction {
                account_id,
                statement_id: None,
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents,
                raw_description: raw.to_string(),
                clean_description: clean.to_string(),
                merchant_id,
                category_id,
                category_source: source,
                confidence: if needs_review { 0.4 } else { 1.0 },
                transfer_group_id: None,
                fingerprint: fp.to_string(),
                reference: None,
                fx_amount: None,
                fx_currency: None,
                source_page: None,
                source_line: None,
                merchant_city: None,
                merchant_province: None,
                merchant_country: None,
            })
            .unwrap()
            .unwrap();
        if needs_review {
            db.update_transaction_category(id, category_id, source, 0.4, true, review_reason)
                .unwrap();
        }
        id
    }

    fn parse_tool_text_json(resp: &Value) -> (Value, bool) {
        let result = resp.get("result").expect("response must have result");
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .expect("tool content text");
        let parsed = serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()));
        (parsed, is_error)
    }

    #[test]
    fn mcp_initialize_notifications_and_ping() {
        let (db, cfg, _tmp) = setup_test_env();

        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0" }
            }
        });
        let resp = handle_mcp_request(&db, &cfg, &init_req).expect("initialize response");
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(resp["result"]["serverInfo"]["name"], MCP_SERVER_NAME);
        assert!(resp["result"]["capabilities"]["tools"].is_object());
        assert!(resp["result"]["capabilities"]["resources"].is_object());

        // Notification must return None (no response written to stdout).
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        assert!(handle_mcp_request(&db, &cfg, &notif).is_none());

        // Ping must return empty object.
        let ping = json!({
            "jsonrpc": "2.0",
            "id": "p1",
            "method": "ping"
        });
        let ping_resp = handle_mcp_request(&db, &cfg, &ping).expect("ping response");
        assert_eq!(ping_resp["id"], "p1");
        assert_eq!(ping_resp["result"], json!({}));
    }

    #[test]
    fn mcp_tools_list_exposes_all_tools() {
        let (db, cfg, _tmp) = setup_test_env();
        let req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        });
        let resp = handle_mcp_request(&db, &cfg, &req).unwrap();
        let tools = resp["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 16);

        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for expected in [
            "get_spending_summary",
            "query_transactions",
            "list_accounts",
            "list_categories",
            "get_burn_and_cashflow",
            "get_net_worth",
            "get_recurring_and_anomalies",
            "get_review_queue",
            "list_statements",
            "list_transfers",
            "list_purchase_reviews",
            "get_budget_status",
            "get_goal_progress",
            "classify_transaction",
            "run_categorization",
            "get_ai_and_learning_status",
        ] {
            assert!(
                names.contains(&expected),
                "Expected tool '{}' in tools/list",
                expected
            );
        }
    }

    #[test]
    fn paged_tools_are_read_only_and_reject_invalid_page_arguments() {
        let (db, cfg, _tmp) = setup_test_env();
        for name in [
            "list_statements",
            "list_transfers",
            "list_purchase_reviews",
            "get_budget_status",
            "get_goal_progress",
        ] {
            let result = call_tool(&db, &cfg, name, &json!({})).unwrap();
            assert_eq!(result["items"], json!([]));
            assert!(result["next_offset"].is_null());
            for bad in [
                json!({"limit":0}),
                json!({"limit":101}),
                json!({"offset":-1}),
                json!({"delete":true}),
            ] {
                assert!(call_tool(&db, &cfg, name, &bad).is_err());
            }
        }
        let acc = db
            .upsert_account("Example", AccountType::Chequing, "1111", None, "CAD")
            .unwrap();
        for i in 0..4 {
            let id = insert_txn(
                &db,
                acc.id,
                "2025-05-10",
                -12000,
                "Store",
                "Store",
                None,
                None,
                CategorySource::User,
                false,
                None,
                &format!("page-{i}"),
            );
            if i < 2 {
                db.set_transaction_transfer_group(id, Some("pair")).unwrap();
            }
        }
        for name in ["list_transfers", "list_purchase_reviews"] {
            let first = call_tool(&db, &cfg, name, &json!({"limit":1})).unwrap();
            assert_eq!(first["next_offset"], 1);
            let second = call_tool(&db, &cfg, name, &json!({"limit":1,"offset":1})).unwrap();
            assert_ne!(first["items"], second["items"]);
            assert!(second["next_offset"].is_null());
        }
    }

    #[test]
    fn mcp_get_spending_summary_returns_detailed_analysis() {
        let (db, cfg, _tmp) = setup_test_env();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();

        insert_txn(
            &db,
            acc.id,
            "2025-05-10",
            -12_000,
            "COSTCO WHOLESALE",
            "Costco",
            None,
            Some(groceries.id),
            CategorySource::User,
            false,
            None,
            "sp-1",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-05-15",
            -4_500,
            "LOCAL RAMEN",
            "Local Ramen",
            None,
            Some(dining.id),
            CategorySource::User,
            false,
            None,
            "sp-2",
        );

        let req = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "get_spending_summary",
                "arguments": {
                    "start_date": "2025-05-01",
                    "end_date": "2025-05-31"
                }
            }
        });
        let resp = handle_mcp_request(&db, &cfg, &req).unwrap();
        let (payload, is_error) = parse_tool_text_json(&resp);
        assert!(!is_error, "unexpected error: {:?}", payload);
        assert_eq!(payload["breakdown"]["total_spend_cents"], 16_500);
        assert_eq!(payload["essential_cents"], 12_000);
        assert_eq!(payload["discretionary_cents"], 4_500);
        assert_eq!(payload["txn_count"], 2);
        assert!(payload["breakdown"]["merchants"][0]["pace_30d_cents"].is_number());
        assert_eq!(payload["weekday_spending"].as_array().unwrap().len(), 7);

        // Filter to essential only
        let ess_req = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "get_spending_summary",
                "arguments": {
                    "start_date": "2025-05-01",
                    "end_date": "2025-05-31",
                    "kind": "essential"
                }
            }
        });
        let ess_resp = handle_mcp_request(&db, &cfg, &ess_req).unwrap();
        let (ess_payload, ess_err) = parse_tool_text_json(&ess_resp);
        assert!(!ess_err);
        assert_eq!(ess_payload["breakdown"]["total_spend_cents"], 12_000);
        assert_eq!(ess_payload["discretionary_cents"], 0);
    }

    #[test]
    fn mcp_review_queue_sorts_most_repeated_identified_groups_first_and_filters_unidentified() {
        let (db, cfg, _tmp) = setup_test_env();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "1234", None, "CAD")
            .unwrap();
        let m_cafe = db.upsert_merchant("Mystery Cafe", None).unwrap();
        let m_gym = db.upsert_merchant("Local Climbing Gym", None).unwrap();

        // 3 unidentified "POS Purchase" txns (large total, should still sort AFTER identified groups!)
        for idx in 1..=3 {
            insert_txn(
                &db,
                acc.id,
                &format!("2025-06-0{}", idx),
                -50_000,
                "POS PURCHASE 999",
                "POS Purchase",
                None,
                None,
                CategorySource::Uncategorized,
                true,
                Some("Uncategorized"),
                &format!("unid-{}", idx),
            );
        }

        // 1 transaction for Local Climbing Gym ($120)
        insert_txn(
            &db,
            acc.id,
            "2025-06-05",
            -12_000,
            "LOCAL CLIMBING GYM",
            "Local Climbing Gym",
            Some(m_gym.id),
            None,
            CategorySource::Uncategorized,
            true,
            Some("Uncategorized"),
            "gym-1",
        );

        // 2 transactions for Mystery Cafe ($10 each = $20 total) -> more repeated than Gym!
        insert_txn(
            &db,
            acc.id,
            "2025-06-06",
            -1_000,
            "MYSTERY CAFE #1",
            "Mystery Cafe",
            Some(m_cafe.id),
            None,
            CategorySource::Uncategorized,
            true,
            Some("Low confidence"),
            "cafe-1",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-06-07",
            -1_000,
            "MYSTERY CAFE #2",
            "Mystery Cafe",
            Some(m_cafe.id),
            None,
            CategorySource::Uncategorized,
            true,
            Some("Low confidence"),
            "cafe-2",
        );

        let req = json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "get_review_queue",
                "arguments": {}
            }
        });
        let resp = handle_mcp_request(&db, &cfg, &req).unwrap();
        let (payload, is_err) = parse_tool_text_json(&resp);
        assert!(!is_err);
        assert_eq!(payload["total_review_transactions"], 6);
        assert_eq!(payload["unidentified_group_count"], 1);

        let groups = payload["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 3);
        // 1st: Mystery Cafe (identified, count=2)
        assert_eq!(groups[0]["merchant_label"], "Mystery Cafe");
        assert_eq!(groups[0]["is_unidentified"], false);
        assert_eq!(groups[0]["txn_count"], 2);
        // 2nd: Local Climbing Gym (identified, count=1)
        assert_eq!(groups[1]["merchant_label"], "Local Climbing Gym");
        assert_eq!(groups[1]["is_unidentified"], false);
        assert_eq!(groups[1]["txn_count"], 1);
        // 3rd: POS Purchase (unidentified, count=3) sorted after identified groups
        assert_eq!(groups[2]["merchant_label"], "POS Purchase");
        assert_eq!(groups[2]["is_unidentified"], true);
        assert_eq!(groups[2]["txn_count"], 3);

        // With hide_unidentified: true
        let hidden_req = json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "get_review_queue",
                "arguments": { "hide_unidentified": true }
            }
        });
        let hidden_resp = handle_mcp_request(&db, &cfg, &hidden_req).unwrap();
        let (hidden_payload, hidden_err) = parse_tool_text_json(&hidden_resp);
        assert!(!hidden_err);
        assert_eq!(hidden_payload["groups"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn mcp_classify_transaction_updates_ledger_merchant_memory_and_learning_examples() {
        let (db, cfg, _tmp) = setup_test_env();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let merch = db.upsert_merchant("Artisan Bakery", None).unwrap();

        let t1 = insert_txn(
            &db,
            acc.id,
            "2025-06-01",
            -1_450,
            "ARTISAN BAKERY VANCOUVER",
            "Artisan Bakery",
            Some(merch.id),
            None,
            CategorySource::Uncategorized,
            true,
            Some("Uncategorized"),
            "cls-1",
        );
        let t2 = insert_txn(
            &db,
            acc.id,
            "2025-06-10",
            -1_650,
            "ARTISAN BAKERY VANCOUVER",
            "Artisan Bakery",
            Some(merch.id),
            None,
            CategorySource::Uncategorized,
            true,
            Some("Uncategorized"),
            "cls-2",
        );

        // Classify single txn by category path
        let req1 = json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "tools/call",
            "params": {
                "name": "classify_transaction",
                "arguments": {
                    "transaction_id": t1,
                    "category": "Food > Coffee & Cafes"
                }
            }
        });
        let resp1 = handle_mcp_request(&db, &cfg, &req1).unwrap();
        let (p1, err1) = parse_tool_text_json(&resp1);
        assert!(!err1, "unexpected error: {:?}", p1);
        assert_eq!(p1["category_name"], "Food > Coffee & Cafes");
        assert_eq!(p1["applied_to_merchant"], false);
        assert_eq!(p1["updated_transactions"], 1);
        assert_eq!(p1["learning_examples_total"], 1);

        let updated_t1 = db.get_transaction(t1).unwrap().unwrap();
        assert_eq!(updated_t1.category_source, CategorySource::User);
        assert!(!updated_t1.needs_review);

        // Classify with apply_to_merchant=true by numeric category ID
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        let req2 = json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "tools/call",
            "params": {
                "name": "classify_transaction",
                "arguments": {
                    "transaction_id": t2,
                    "category": dining.id,
                    "apply_to_merchant": true
                }
            }
        });
        let resp2 = handle_mcp_request(&db, &cfg, &req2).unwrap();
        let (p2, err2) = parse_tool_text_json(&resp2);
        assert!(!err2, "unexpected error: {:?}", p2);
        assert_eq!(p2["applied_to_merchant"], true);
        assert_eq!(p2["updated_transactions"], 2);
        assert_eq!(p2["category_id"], dining.id);

        assert_eq!(
            db.get_transaction(t1).unwrap().unwrap().category_id,
            Some(dining.id)
        );
        assert_eq!(
            db.get_transaction(t2).unwrap().unwrap().category_id,
            Some(dining.id)
        );
        assert_eq!(
            db.get_merchant(merch.id)
                .unwrap()
                .unwrap()
                .default_category_id,
            Some(dining.id)
        );
    }

    #[test]
    fn mcp_get_ai_and_learning_status_returns_runtime_config_and_micro_model_stats() {
        let (db, cfg, _tmp) = setup_test_env();
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        db.record_learning_example(
            "Danbo Ramen",
            "RAMEN DANBO VANCOUVER",
            "Danbo Ramen",
            -2200,
            None,
            dining.id,
            "user",
        )
        .unwrap();

        let req = json!({
            "jsonrpc": "2.0",
            "id": 40,
            "method": "tools/call",
            "params": {
                "name": "get_ai_and_learning_status",
                "arguments": {}
            }
        });
        let resp = handle_mcp_request(&db, &cfg, &req).unwrap();
        let (payload, is_err) = parse_tool_text_json(&resp);
        assert!(!is_err);
        assert_eq!(payload["ai_config"]["ai_backend"], "auto");
        assert_eq!(payload["ai_config"]["llama_port"], 11435);
        assert_eq!(payload["learning_examples_count"], 1);
        assert_eq!(
            payload["recent_learning_examples"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            payload["in_app_micro_model"]["vocab_size"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(payload["in_app_micro_model"]["learning_examples_used"], 1);
        assert!(payload["llama_runtime"]["endpoint"].is_string());
    }

    #[test]
    fn mcp_resources_list_and_read() {
        let (db, cfg, _tmp) = setup_test_env();
        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 50,
            "method": "resources/list",
            "params": {}
        });
        let list_resp = handle_mcp_request(&db, &cfg, &list_req).unwrap();
        let resources = list_resp["result"]["resources"].as_array().unwrap();
        assert_eq!(resources.len(), 4);

        for uri in [
            "finance://summary/overview",
            "finance://accounts",
            "finance://categories",
            "finance://learning/examples",
        ] {
            let read_req = json!({
                "jsonrpc": "2.0",
                "id": 51,
                "method": "resources/read",
                "params": { "uri": uri }
            });
            let read_resp = handle_mcp_request(&db, &cfg, &read_req).unwrap();
            let contents = read_resp["result"]["contents"].as_array().unwrap();
            assert_eq!(contents.len(), 1);
            assert_eq!(contents[0]["uri"], uri);
            assert_eq!(contents[0]["mimeType"], "application/json");
            let text = contents[0]["text"].as_str().unwrap();
            let parsed: Value = serde_json::from_str(text).expect("valid JSON resource");
            assert!(parsed.is_object());
        }

        // Unknown resource URI returns error
        let bad_uri = json!({
            "jsonrpc": "2.0",
            "id": 52,
            "method": "resources/read",
            "params": { "uri": "finance://does/not/exist" }
        });
        let bad_resp = handle_mcp_request(&db, &cfg, &bad_uri).unwrap();
        assert_eq!(bad_resp["error"]["code"], MCP_RESOURCE_NOT_FOUND);
    }

    #[test]
    fn mcp_error_handling_for_invalid_method_tool_and_params() {
        let (db, cfg, _tmp) = setup_test_env();

        // Unknown JSON-RPC method -> -32601
        let bad_method = json!({
            "jsonrpc": "2.0",
            "id": 60,
            "method": "nonexistent/method",
            "params": {}
        });
        let resp = handle_mcp_request(&db, &cfg, &bad_method).unwrap();
        assert_eq!(resp["error"]["code"], JSONRPC_METHOD_NOT_FOUND);

        // Unknown tool -> isError: true
        let bad_tool = json!({
            "jsonrpc": "2.0",
            "id": 61,
            "method": "tools/call",
            "params": { "name": "does_not_exist", "arguments": {} }
        });
        let resp2 = handle_mcp_request(&db, &cfg, &bad_tool).unwrap();
        let (val2, is_err2) = parse_tool_text_json(&resp2);
        assert!(is_err2);
        assert!(val2.as_str().unwrap().contains("Unknown tool"));

        // Invalid tool input (nonexistent transaction) -> isError: true
        let bad_classify = json!({
            "jsonrpc": "2.0",
            "id": 62,
            "method": "tools/call",
            "params": {
                "name": "classify_transaction",
                "arguments": { "transaction_id": 99999, "category": "Food > Restaurants" }
            }
        });
        let resp3 = handle_mcp_request(&db, &cfg, &bad_classify).unwrap();
        let (val3, is_err3) = parse_tool_text_json(&resp3);
        assert!(is_err3);
        assert!(val3.as_str().unwrap().contains("not found"));

        // Invalid date in get_spending_summary -> isError: true
        let bad_date = json!({
            "jsonrpc": "2.0",
            "id": 63,
            "method": "tools/call",
            "params": {
                "name": "get_spending_summary",
                "arguments": { "start_date": "not-a-date" }
            }
        });
        let resp4 = handle_mcp_request(&db, &cfg, &bad_date).unwrap();
        let (_, is_err4) = parse_tool_text_json(&resp4);
        assert!(is_err4);

        // Out-of-schema numeric inputs and extreme dates are tool errors, never panics.
        for (name, args) in [
            ("get_burn_and_cashflow", json!({ "months": 0 })),
            ("get_burn_and_cashflow", json!({ "months": 100000 })),
            (
                "get_spending_summary",
                json!({ "start_date": "+262142-12-31", "days": 3650 }),
            ),
            (
                "get_spending_summary",
                json!({ "end_date": "-262143-01-01", "days": 3650 }),
            ),
        ] {
            let req = json!({
                "jsonrpc": "2.0",
                "id": 64,
                "method": "tools/call",
                "params": { "name": name, "arguments": args }
            });
            let resp = handle_mcp_request(&db, &cfg, &req).unwrap();
            let (_, is_err) = parse_tool_text_json(&resp);
            assert!(is_err, "{name} {args}");
        }
    }

    #[test]
    fn mcp_stdio_loop_and_sample_client_config() {
        let (db, cfg, _tmp) = setup_test_env();
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            "{invalid json}\n"
        );
        let mut out = Vec::new();
        run_mcp_io(&db, &cfg, Cursor::new(input.as_bytes()), &mut out).unwrap();

        let output_str = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = output_str.lines().collect();
        // 3 responses (initialize, ping, parse error); notification produces no line.
        assert_eq!(lines.len(), 3);
        let r0: Value = serde_json::from_str(lines[0]).unwrap();
        let r1: Value = serde_json::from_str(lines[1]).unwrap();
        let r2: Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(r0["id"], 1);
        assert_eq!(r1["id"], 2);
        assert_eq!(r2["error"]["code"], JSONRPC_PARSE_ERROR);

        let snippet = sample_mcp_client_config(
            Path::new("/usr/local/bin/tally"),
            Some(Path::new("/data/finance")),
        );
        let parsed: Value = serde_json::from_str(&snippet).unwrap();
        assert_eq!(
            parsed["mcpServers"]["tally"]["command"],
            "/usr/local/bin/tally"
        );
        assert_eq!(
            parsed["mcpServers"]["tally"]["args"],
            json!(["--data-dir", "/data/finance", "mcp"])
        );
    }

    #[test]
    fn mcp_query_accounts_categories_burn_networth_recurring_and_categorize_tools() {
        let (db, cfg, _tmp) = setup_test_env();
        let acc = db
            .upsert_account(
                "RBC",
                AccountType::Chequing,
                "4321",
                Some("Main Chequing"),
                "CAD",
            )
            .unwrap();
        db.record_balance_snapshot(
            Some(acc.id),
            None,
            NaiveDate::from_ymd_opt(2025, 6, 30).unwrap(),
            500_000,
            "statement",
            None,
            None,
        )
        .unwrap();

        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let payroll = db
            .find_category_by_path("Income > Payroll & Salary")
            .unwrap()
            .unwrap();

        insert_txn(
            &db,
            acc.id,
            "2025-06-01",
            400_000,
            "PAYROLL DEPOSIT",
            "Payroll",
            None,
            Some(payroll.id),
            CategorySource::User,
            false,
            None,
            "t-pay",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-06-12",
            -15_000,
            "SAFEWAY GROCERY",
            "Safeway",
            None,
            Some(groceries.id),
            CategorySource::User,
            false,
            None,
            "t-groc",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-06-15",
            -650,
            "STARBUCKS COFFEE #1234",
            "Starbucks",
            None,
            None,
            CategorySource::Uncategorized,
            false,
            None,
            "t-sbux",
        );

        // query_transactions
        let q_resp = handle_mcp_request(
            &db,
            &cfg,
            &json!({
                "jsonrpc": "2.0",
                "id": 70,
                "method": "tools/call",
                "params": {
                    "name": "query_transactions",
                    "arguments": { "search": "Safeway", "limit": 10 }
                }
            }),
        )
        .unwrap();
        let (q_val, q_err) = parse_tool_text_json(&q_resp);
        assert!(!q_err);
        assert_eq!(q_val["count"], 1);

        // list_accounts
        let acc_resp = handle_mcp_request(
            &db,
            &cfg,
            &json!({
                "jsonrpc": "2.0",
                "id": 71,
                "method": "tools/call",
                "params": { "name": "list_accounts", "arguments": {} }
            }),
        )
        .unwrap();
        let (acc_val, acc_err) = parse_tool_text_json(&acc_resp);
        assert!(!acc_err);
        assert_eq!(acc_val["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(
            acc_val["accounts"][0]["latest_snapshot"]["balance_cents"],
            500_000
        );

        // list_categories
        let cat_resp = handle_mcp_request(
            &db,
            &cfg,
            &json!({
                "jsonrpc": "2.0",
                "id": 72,
                "method": "tools/call",
                "params": { "name": "list_categories", "arguments": {} }
            }),
        )
        .unwrap();
        let (cat_val, cat_err) = parse_tool_text_json(&cat_resp);
        assert!(!cat_err);
        assert!(cat_val["count"].as_u64().unwrap() > 10);

        // get_burn_and_cashflow
        let burn_resp = handle_mcp_request(
            &db,
            &cfg,
            &json!({
                "jsonrpc": "2.0",
                "id": 73,
                "method": "tools/call",
                "params": { "name": "get_burn_and_cashflow", "arguments": { "months": 6 } }
            }),
        )
        .unwrap();
        let (burn_val, burn_err) = parse_tool_text_json(&burn_resp);
        assert!(!burn_err);
        assert_eq!(burn_val["cash_flow"]["trailing_12m_income_cents"], 400_000);

        // get_net_worth
        let nw_resp = handle_mcp_request(
            &db,
            &cfg,
            &json!({
                "jsonrpc": "2.0",
                "id": 74,
                "method": "tools/call",
                "params": { "name": "get_net_worth", "arguments": {} }
            }),
        )
        .unwrap();
        let (nw_val, nw_err) = parse_tool_text_json(&nw_resp);
        assert!(!nw_err);
        assert_eq!(nw_val["current_net_worth_cents"], 500_000);

        // get_recurring_and_anomalies
        let rec_resp = handle_mcp_request(
            &db,
            &cfg,
            &json!({
                "jsonrpc": "2.0",
                "id": 75,
                "method": "tools/call",
                "params": { "name": "get_recurring_and_anomalies", "arguments": { "anomaly_threshold_cents": 10_000 } }
            }),
        )
        .unwrap();
        let (rec_val, rec_err) = parse_tool_text_json(&rec_resp);
        assert!(!rec_err);
        assert!(rec_val["recurring"].is_array());
        assert!(!rec_val["anomalies"].as_array().unwrap().is_empty());

        // run_categorization (with use_llm: false so deterministic + micro-model runs fast offline)
        let cat_run_resp = handle_mcp_request(
            &db,
            &cfg,
            &json!({
                "jsonrpc": "2.0",
                "id": 76,
                "method": "tools/call",
                "params": { "name": "run_categorization", "arguments": { "use_llm": false } }
            }),
        )
        .unwrap();
        let (run_val, run_err) = parse_tool_text_json(&cat_run_resp);
        assert!(!run_err);
        assert_eq!(run_val["total"], 1);
        assert!(run_val["builtin_rule"].as_u64().unwrap() >= 1);
    }

    #[test]
    fn mcp_review_queue_caps_transaction_ids_at_50_with_full_count() {
        let (db, cfg, _tmp) = setup_test_env();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "1234", None, "CAD")
            .unwrap();
        let merch = db.upsert_merchant("Busy Cafe", None).unwrap();

        for i in 0..60 {
            insert_txn(
                &db,
                acc.id,
                "2025-06-05",
                -1_000 - i,
                "BUSY CAFE",
                "Busy Cafe",
                Some(merch.id),
                None,
                CategorySource::Uncategorized,
                true,
                Some("Low confidence"),
                &format!("cap-{i}"),
            );
        }

        let req = json!({
            "jsonrpc": "2.0",
            "id": 90,
            "method": "tools/call",
            "params": { "name": "get_review_queue", "arguments": {} }
        });
        let resp = handle_mcp_request(&db, &cfg, &req).unwrap();
        let (payload, is_err) = parse_tool_text_json(&resp);
        assert!(!is_err);
        let groups = payload["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["transaction_count"], 60);
        assert_eq!(groups[0]["txn_count"], 60);
        assert_eq!(groups[0]["transaction_ids"].as_array().unwrap().len(), 50);
    }
}

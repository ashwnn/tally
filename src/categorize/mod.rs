pub mod cleaner;
pub mod embeddings;
pub mod in_app_model;
pub mod local_runtime;
pub mod ollama;
pub mod rules;

use crate::config::{AiBackendMode, AppConfig};
use crate::db::{Database, NewTransaction, TransactionFilter};
use crate::error::{FinanceError, Result};
use crate::models::{
    format_cents, AccountType, CategorySource, LlmLearningExample, Merchant, Transaction,
    TransactionView,
};
use chrono::{Datelike, NaiveDate};
use in_app_model::{InAppMicroModel, MicroModelPrediction};
use local_runtime::{
    discover_gguf_model, discover_llama_server_binary, global_llama_manager, LlamaOpenAiClient,
};
use ollama::{
    FewShotExample, LearnedCorrection, LlmClassifyInput, LlmClassifyOutput, OllamaClient,
};
use rules::CompiledRules;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CascadeProgress {
    pub phase: String,
    pub current: usize,
    pub total: usize,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CascadeStats {
    pub total: usize,
    pub user_rule: usize,
    pub merchant_memory: usize,
    pub builtin_rule: usize,
    #[serde(default)]
    pub fuzzy_keyword: usize,
    pub embedding_match: usize,
    pub llm_classified: usize,
    #[serde(default)]
    pub in_app_model: usize,
    pub needs_review: usize,
    pub uncategorized: usize,
    pub ollama_available: bool,
    #[serde(default)]
    pub active_backend: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabelledSample {
    pub raw_description: String,
    pub amount_cents: i64,
    pub merchant_city: Option<String>,
    pub expected_category: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccuracyReport {
    pub total: usize,
    pub correct: usize,
    pub accuracy: f64,
    pub per_category: Vec<(String, usize, usize, f64)>,
    pub cascade_shares: CascadeStats,
}

struct SavepointGuard<'a> {
    db: &'a Database,
    name: &'static str,
    committed: bool,
}

impl<'a> SavepointGuard<'a> {
    fn begin(db: &'a Database, name: &'static str) -> Result<Self> {
        db.conn().execute_batch(&format!("SAVEPOINT {};", name))?;
        Ok(Self {
            db,
            name,
            committed: false,
        })
    }

    fn commit(mut self) -> Result<()> {
        self.db
            .conn()
            .execute_batch(&format!("RELEASE SAVEPOINT {};", self.name))?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for SavepointGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.db.conn().execute_batch(&format!(
                "ROLLBACK TO SAVEPOINT {0}; RELEASE SAVEPOINT {0};",
                self.name
            ));
        }
    }
}

enum ActiveLlmBackend {
    LlamaCpp(LlamaOpenAiClient),
    Ollama(OllamaClient),
}

impl ActiveLlmBackend {
    fn label(&self) -> String {
        match self {
            ActiveLlmBackend::LlamaCpp(c) => format!("llama.cpp:{}", c.model_name()),
            ActiveLlmBackend::Ollama(c) => format!("ollama:{}", c.model()),
        }
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        match self {
            ActiveLlmBackend::LlamaCpp(c) => c.embed(text),
            ActiveLlmBackend::Ollama(c) => c.embed(text),
        }
    }

    fn classify_batch_with_learning(
        &self,
        items: &[LlmClassifyInput],
        categories: &[(i64, String)],
        examples: &[FewShotExample],
        corrections: &[LearnedCorrection],
    ) -> Result<Vec<LlmClassifyOutput>> {
        match self {
            ActiveLlmBackend::LlamaCpp(c) => {
                c.classify_batch_with_learning(items, categories, examples, corrections)
            }
            ActiveLlmBackend::Ollama(c) => {
                c.classify_batch_with_learning(items, categories, examples, corrections)
            }
        }
    }
}

fn resolve_llm_backend(config: &AppConfig, use_llm: bool) -> Result<Option<ActiveLlmBackend>> {
    if !use_llm {
        return Ok(None);
    }

    match config.ai_backend {
        AiBackendMode::InAppMicroModel => Ok(None),
        AiBackendMode::Ollama => {
            // Validate loopback security policy upfront; security violations must propagate.
            let client = OllamaClient::new(config)?;
            match client.health_check() {
                Ok(models) if ollama_model_is_installed(&models, client.model()) => {
                    Ok(Some(ActiveLlmBackend::Ollama(client)))
                }
                Ok(models) => Err(FinanceError::Ollama(format!(
                    "Configured Ollama chat model '{}' is not installed. Installed models: {}. Choose an installed model in Settings > Local models or run `ollama pull {}`.",
                    client.model(),
                    if models.is_empty() { "none".into() } else { models.join(", ") },
                    client.model()
                ))),
                Err(err) => {
                    log::info!(
                        "Local Ollama unreachable ({}); falling back to in-app micro-model",
                        err
                    );
                    Ok(None)
                }
            }
        }
        AiBackendMode::ManagedLlamaCpp => try_connect_or_start_llama(config),
        AiBackendMode::Auto => {
            // Enforce Ollama loopback URL policy whenever Auto mode may touch Ollama.
            let ollama_client = OllamaClient::new(config)?;

            // 1. Prefer managed llama.cpp when already running or when binary + GGUF model are present.
            if let Some(llama) = try_connect_or_start_llama(config)? {
                return Ok(Some(llama));
            }

            // 2. Otherwise try local Ollama.
            match ollama_client.health_check() {
                Ok(models) if ollama_model_is_installed(&models, ollama_client.model()) => {
                    Ok(Some(ActiveLlmBackend::Ollama(ollama_client)))
                }
                Ok(models) => {
                    log::info!(
                        "Configured Ollama chat model '{}' is not installed (available: {}); falling back to in-app micro-model",
                        ollama_client.model(),
                        if models.is_empty() { "none".into() } else { models.join(", ") }
                    );
                    Ok(None)
                }
                Err(err) => {
                    log::info!(
                        "Local Ollama unreachable ({}); falling back to in-app micro-model",
                        err
                    );
                    Ok(None)
                }
            }
        }
    }
}

fn ollama_model_is_installed(models: &[String], configured: &str) -> bool {
    models
        .iter()
        .any(|model| model.eq_ignore_ascii_case(configured.trim()))
}

#[cfg(test)]
mod ollama_backend_tests {
    use super::ollama_model_is_installed;

    #[test]
    fn configured_ollama_model_must_match_an_installed_tag() {
        let installed = vec![
            "gemma3:1b".to_string(),
            "nomic-embed-text:latest".to_string(),
        ];
        assert!(ollama_model_is_installed(&installed, "gemma3:1b"));
        assert!(ollama_model_is_installed(&installed, " GEMMA3:1B "));
        assert!(!ollama_model_is_installed(
            &installed,
            "qwen2.5:7b-instruct"
        ));
    }
}

fn try_connect_or_start_llama(config: &AppConfig) -> Result<Option<ActiveLlmBackend>> {
    let client = LlamaOpenAiClient::from_config(config)?;
    if client.health_check().is_ok() {
        return Ok(Some(ActiveLlmBackend::LlamaCpp(client)));
    }

    if !config.auto_start_llama_server {
        return Ok(None);
    }

    if discover_llama_server_binary(config).is_none() || discover_gguf_model(config).is_none() {
        return Ok(None);
    }

    let mgr_arc = global_llama_manager();
    let start_res = match mgr_arc.lock() {
        Ok(mut mgr) => mgr.start(config),
        Err(poisoned) => poisoned.into_inner().start(config),
    };

    match start_res {
        Ok(_) => {
            let ready_client = LlamaOpenAiClient::from_config(config)?;
            if ready_client.health_check().is_ok() {
                Ok(Some(ActiveLlmBackend::LlamaCpp(ready_client)))
            } else {
                Ok(None)
            }
        }
        Err(err) => {
            log::info!("Managed llama-server unavailable ({})", err);
            Ok(None)
        }
    }
}

/// Run the deterministic-first -> local-LLM -> in-app micro-model categorization cascade on either
/// uncategorized transactions (`txn_ids == None`) or the specified `txn_ids`,
/// preserving existing `CategorySource::User` assignments.
pub fn run_categorization_cascade(
    db: &Database,
    config: &AppConfig,
    txn_ids: Option<&[i64]>,
    use_ollama: bool,
) -> Result<CascadeStats> {
    run_categorization_cascade_with_progress(db, config, txn_ids, use_ollama, |_| {})
}

/// Run the categorization cascade while emitting phase-level progress callbacks for UI feedback.
pub fn run_categorization_cascade_with_progress<F>(
    db: &Database,
    config: &AppConfig,
    txn_ids: Option<&[i64]>,
    use_ollama: bool,
    mut on_progress: F,
) -> Result<CascadeStats>
where
    F: FnMut(CascadeProgress),
{
    let mut all_views = db.query_transactions(&TransactionFilter::default())?;
    let mut targets = collect_target_transactions(db, &all_views, txn_ids)?;

    if targets.is_empty() {
        return Ok(CascadeStats::default());
    }

    let total_targets = targets.len();
    let mut stats = CascadeStats {
        total: total_targets,
        active_backend: "deterministic".to_string(),
        ..Default::default()
    };

    let all_rules = db.list_rules()?;
    let compiled_rules = CompiledRules::compile(&all_rules);
    let categories = db.list_categories()?;
    let cat_display = db.category_display_map()?;
    let cat_path_to_id: HashMap<String, i64> = cat_display
        .iter()
        .map(|(&id, name)| (name.clone(), id))
        .collect();
    let valid_cat_ids: HashSet<i64> = categories.iter().map(|c| c.id).collect();
    let mut merchants = db.list_merchants()?;
    let mut exact_merchants = HashMap::new();
    for (index, merchant) in merchants.iter().enumerate() {
        index_merchant_names(&mut exact_merchants, index, merchant);
    }

    // Track resolved Step-1 merchant info for all_views (for recurring hints & embeddings).
    let mut updated_merchant_map: HashMap<i64, (Option<i64>, String)> = HashMap::new();
    let mut remaining: Vec<Transaction> = Vec::new();

    on_progress(CascadeProgress {
        phase: "deterministic".to_string(),
        current: 0,
        total: total_targets,
    });

    // Steps 1, 2a, 2b, 3a, 3b wrapped in a SQLite savepoint for massive batch speedups.
    {
        let sp = SavepointGuard::begin(db, "lfm_cat_det")?;
        for (idx, mut txn) in targets.drain(..).enumerate() {
            let resolved_merchant = step1_clean_and_resolve_merchant(
                db,
                &mut txn,
                &mut merchants,
                &mut exact_merchants,
            )?;
            updated_merchant_map.insert(txn.id, (txn.merchant_id, txn.clean_description.clone()));

            let merchant_name = resolved_merchant
                .as_ref()
                .map(|m| m.canonical_name.as_str());

            // Step 2a: User rules (pre-compiled, non-builtin / priority >= 100)
            if let Some(rule) = compiled_rules.match_user(&txn, merchant_name) {
                if valid_cat_ids.contains(&rule.category_id) {
                    write_auto_category(
                        db,
                        txn.id,
                        Some(rule.category_id),
                        CategorySource::Rule,
                        1.0,
                        false,
                        None,
                    )?;
                    stats.user_rule += 1;
                    if (idx + 1) % 25 == 0 || idx + 1 == total_targets {
                        on_progress(CascadeProgress {
                            phase: "deterministic".to_string(),
                            current: idx + 1,
                            total: total_targets,
                        });
                    }
                    continue;
                }
            }

            // Step 2b: Merchant memory
            if let Some(ref merch) = resolved_merchant {
                if let Some(def_cat_id) = merch.default_category_id {
                    if valid_cat_ids.contains(&def_cat_id) {
                        write_auto_category(
                            db,
                            txn.id,
                            Some(def_cat_id),
                            CategorySource::MerchantMemory,
                            0.95,
                            false,
                            None,
                        )?;
                        stats.merchant_memory += 1;
                        if (idx + 1) % 25 == 0 || idx + 1 == total_targets {
                            on_progress(CascadeProgress {
                                phase: "deterministic".to_string(),
                                current: idx + 1,
                                total: total_targets,
                            });
                        }
                        continue;
                    }
                }
            }

            // Step 3a: Built-in rules (pre-compiled)
            if let Some(rule) = compiled_rules.match_builtin(&txn, merchant_name) {
                if valid_cat_ids.contains(&rule.category_id) {
                    let conf = 0.90_f32;
                    let needs_review = conf < config.review_confidence_threshold;
                    write_auto_category(
                        db,
                        txn.id,
                        Some(rule.category_id),
                        CategorySource::Rule,
                        conf,
                        needs_review,
                        None,
                    )?;
                    stats.builtin_rule += 1;
                    if needs_review {
                        stats.needs_review += 1;
                    }
                    if (idx + 1) % 25 == 0 || idx + 1 == total_targets {
                        on_progress(CascadeProgress {
                            phase: "deterministic".to_string(),
                            current: idx + 1,
                            total: total_targets,
                        });
                    }
                    continue;
                }
            }

            // Step 3b: Typo-tolerant lexical heuristic matcher (e.g. "Noode House" -> Restaurants)
            if let Some((cat_id, conf, reason)) = rules::match_fuzzy_keyword_category(
                &txn.raw_description,
                &txn.clean_description,
                merchant_name,
                &cat_path_to_id,
            ) {
                if valid_cat_ids.contains(&cat_id) {
                    let needs_review = conf < config.review_confidence_threshold;
                    let review_msg = if needs_review {
                        Some(reason.as_str())
                    } else {
                        None
                    };
                    write_auto_category(
                        db,
                        txn.id,
                        Some(cat_id),
                        CategorySource::Rule,
                        conf,
                        needs_review,
                        review_msg,
                    )?;
                    stats.fuzzy_keyword += 1;
                    if needs_review {
                        stats.needs_review += 1;
                    }
                    if (idx + 1) % 25 == 0 || idx + 1 == total_targets {
                        on_progress(CascadeProgress {
                            phase: "deterministic".to_string(),
                            current: idx + 1,
                            total: total_targets,
                        });
                    }
                    continue;
                }
            }

            remaining.push(txn);
            if (idx + 1) % 25 == 0 || idx + 1 == total_targets {
                on_progress(CascadeProgress {
                    phase: "deterministic".to_string(),
                    current: idx + 1,
                    total: total_targets,
                });
            }
        }
        sp.commit()?;
    }

    if remaining.is_empty() {
        return Ok(stats);
    }

    // Refresh clean_description & merchant_id on all_views so recurring hints see Step-1 updates.
    for view in &mut all_views {
        if let Some((mid, clean_desc)) = updated_merchant_map.get(&view.txn.id) {
            view.txn.merchant_id = *mid;
            view.txn.clean_description = clean_desc.clone();
        }
    }

    // Step 4: Embedding match via active local LLM backend (managed llama.cpp or Ollama).
    let llm_backend = resolve_llm_backend(config, use_ollama)?;
    if let Some(ref backend) = llm_backend {
        stats.ollama_available = true;
        stats.active_backend = backend.label();
    } else {
        stats.ollama_available = false;
        stats.active_backend = "in_app_micro_model".to_string();
    }

    let mut emb_hints: HashMap<i64, (i64, f32)> = HashMap::new();
    let mut after_embedding: Vec<Transaction> = Vec::new();

    if let Some(ref backend) = llm_backend {
        let emb_total = remaining.len();
        on_progress(CascadeProgress {
            phase: "embeddings".to_string(),
            current: 0,
            total: emb_total,
        });

        let involved_merchant_ids: HashSet<i64> =
            remaining.iter().filter_map(|t| t.merchant_id).collect();
        compute_missing_merchant_embeddings(db, backend, &mut merchants, &involved_merchant_ids)?;

        let has_categorized_embeddings = merchants
            .iter()
            .any(|m| m.default_category_id.is_some() && m.embedding.is_some());
        let merch_by_id: HashMap<i64, &Merchant> = merchants.iter().map(|m| (m.id, m)).collect();
        let disagreement_hint_threshold =
            embedding_hint_threshold(config.embedding_similarity_threshold);

        for (idx, txn) in remaining.into_iter().enumerate() {
            if has_categorized_embeddings {
                let txn_emb: Option<Vec<f32>> = txn
                    .merchant_id
                    .and_then(|mid| merch_by_id.get(&mid))
                    .and_then(|m| m.embedding.clone())
                    .or_else(|| {
                        let text = txn.clean_description.trim();
                        if text.is_empty() {
                            None
                        } else {
                            backend.embed(text).ok()
                        }
                    });

                if let Some(ref emb) = txn_emb {
                    if let Some((_, cat_id, sim)) = embeddings::find_best_merchant_match(
                        emb,
                        &merchants,
                        config.embedding_similarity_threshold,
                    ) {
                        if valid_cat_ids.contains(&cat_id) {
                            let needs_review = sim < config.review_confidence_threshold;
                            let reason = if needs_review {
                                Some("Low embedding similarity confidence")
                            } else {
                                None
                            };
                            write_auto_category(
                                db,
                                txn.id,
                                Some(cat_id),
                                CategorySource::Embedding,
                                sim,
                                needs_review,
                                reason,
                            )?;
                            stats.embedding_match += 1;
                            if needs_review {
                                stats.needs_review += 1;
                            }
                            on_progress(CascadeProgress {
                                phase: "embeddings".to_string(),
                                current: idx + 1,
                                total: emb_total,
                            });
                            continue;
                        }
                    }

                    // Remember best moderate embedding signal to detect LLM vs embedding disagreement.
                    if let Some((_, hint_cat_id, hint_sim)) = embeddings::find_best_merchant_match(
                        emb,
                        &merchants,
                        disagreement_hint_threshold,
                    ) {
                        if valid_cat_ids.contains(&hint_cat_id) {
                            emb_hints.insert(txn.id, (hint_cat_id, hint_sim));
                        }
                    }
                }
            }

            after_embedding.push(txn);
            on_progress(CascadeProgress {
                phase: "embeddings".to_string(),
                current: idx + 1,
                total: emb_total,
            });
        }
    } else {
        after_embedding = remaining;
    }

    // Step 5: Local LLM batch classification (managed llama.cpp or Ollama) with rich user learning.
    let mut llm_results: HashMap<i64, LlmClassifyOutput> = HashMap::new();
    if let Some(ref backend) = llm_backend {
        if !after_embedding.is_empty() {
            let parent_ids: HashSet<i64> = categories.iter().filter_map(|c| c.parent_id).collect();
            let mut llm_categories: Vec<(i64, String)> = categories
                .iter()
                .filter(|c| !parent_ids.contains(&c.id))
                .map(|c| {
                    let label = cat_display
                        .get(&c.id)
                        .cloned()
                        .unwrap_or_else(|| c.name.clone());
                    (c.id, label)
                })
                .collect();
            if llm_categories.is_empty() {
                llm_categories = categories
                    .iter()
                    .map(|c| {
                        let label = cat_display
                            .get(&c.id)
                            .cloned()
                            .unwrap_or_else(|| c.name.clone());
                        (c.id, label)
                    })
                    .collect();
            }
            llm_categories.sort_by(|a, b| a.1.cmp(&b.1));

            let learning_examples = db.list_learning_examples(500)?;
            let user_examples: Vec<&TransactionView> = all_views
                .iter()
                .filter(|v| {
                    v.txn.category_source == CategorySource::User && v.txn.category_id.is_some()
                })
                .collect();

            let recurrence_index = build_recurrence_index(&all_views);
            let batch_size = effective_llm_batch_size(config, backend);
            let llm_total = after_embedding.len();
            let mut processed = 0_usize;

            on_progress(CascadeProgress {
                phase: "llm_classify".to_string(),
                current: 0,
                total: llm_total,
            });

            for chunk in after_embedding.chunks(batch_size) {
                let batch_inputs: Vec<LlmClassifyInput> = chunk
                    .iter()
                    .map(|t| LlmClassifyInput {
                        txn_id: t.id,
                        merchant: t.clean_description.clone(),
                        raw_hint: build_raw_hint(t),
                        amount_cad: format_cents(t.amount_cents),
                        date: t.txn_date.format("%Y-%m-%d").to_string(),
                        location: format_location(t),
                        recurring_hint: detect_recurring_hint(t, &recurrence_index),
                    })
                    .collect();

                let examples = pick_few_shot_examples(
                    &batch_inputs,
                    chunk,
                    &learning_examples,
                    &user_examples,
                    &merchants,
                    &cat_display,
                );
                let corrections =
                    pick_learned_corrections(&batch_inputs, &learning_examples, &cat_display);

                match backend.classify_batch_with_learning(
                    &batch_inputs,
                    &llm_categories,
                    &examples,
                    &corrections,
                ) {
                    Ok(outputs) => {
                        for out in outputs {
                            if valid_cat_ids.contains(&out.category_id) {
                                llm_results.insert(out.txn_id, out);
                            }
                        }
                    }
                    Err(err) => {
                        log::warn!(
                            "LLM classify_batch failed for chunk of {}: {}; retrying split halves",
                            chunk.len(),
                            err
                        );
                        if chunk.len() > 1 {
                            let mid = chunk.len() / 2;
                            for (sub_inputs, sub_chunk) in [
                                (&batch_inputs[..mid], &chunk[..mid]),
                                (&batch_inputs[mid..], &chunk[mid..]),
                            ] {
                                let sub_examples = pick_few_shot_examples(
                                    sub_inputs,
                                    sub_chunk,
                                    &learning_examples,
                                    &user_examples,
                                    &merchants,
                                    &cat_display,
                                );
                                let sub_corrections = pick_learned_corrections(
                                    sub_inputs,
                                    &learning_examples,
                                    &cat_display,
                                );
                                match backend.classify_batch_with_learning(
                                    sub_inputs,
                                    &llm_categories,
                                    &sub_examples,
                                    &sub_corrections,
                                ) {
                                    Ok(outputs) => {
                                        for out in outputs {
                                            if valid_cat_ids.contains(&out.category_id) {
                                                llm_results.insert(out.txn_id, out);
                                            }
                                        }
                                    }
                                    Err(sub_err) => {
                                        log::warn!("LLM retry half-chunk failed: {}", sub_err);
                                    }
                                }
                            }
                        }
                    }
                }

                processed += chunk.len();
                on_progress(CascadeProgress {
                    phase: "llm_classify".to_string(),
                    current: processed,
                    total: llm_total,
                });
            }
        }
    }

    // Missing LLM results need a fallback; high-confidence ones get a second opinion.
    let mut micro_predictions: HashMap<i64, MicroModelPrediction> = HashMap::new();
    let needs_micro: Vec<&Transaction> = after_embedding
        .iter()
        .filter(|t| {
            llm_results
                .get(&t.id)
                .is_none_or(|result| result.confidence >= config.review_confidence_threshold)
        })
        .collect();

    if !needs_micro.is_empty() {
        let micro_total = needs_micro.len();
        on_progress(CascadeProgress {
            phase: "in_app_model".to_string(),
            current: 0,
            total: micro_total,
        });
        let micro_model = InAppMicroModel::train(db)?;
        for (idx, txn) in needs_micro.into_iter().enumerate() {
            if let Some(pred) = micro_model.predict(
                &txn.raw_description,
                &txn.clean_description,
                txn.amount_cents,
            ) {
                if valid_cat_ids.contains(&pred.category_id) && pred.confidence >= 0.45 {
                    micro_predictions.insert(txn.id, pred);
                }
            }
            if (idx + 1) % 25 == 0 || idx + 1 == micro_total {
                on_progress(CascadeProgress {
                    phase: "in_app_model".to_string(),
                    current: idx + 1,
                    total: micro_total,
                });
            }
        }
    }

    // Step 6: Persist LLM + In-App Micro-Model outcomes and route low-confidence / disagreements /
    // uncategorized to Review Queue inside a savepoint.
    {
        let sp = SavepointGuard::begin(db, "lfm_cat_llm")?;
        for txn in after_embedding {
            if let Some(out) = llm_results.remove(&txn.id) {
                let emb_hint = emb_hints.get(&txn.id).copied();
                let disagreed =
                    matches!(emb_hint, Some((emb_cat, _)) if emb_cat != out.category_id);
                let low_conf = out.confidence < config.review_confidence_threshold;

                let (needs_review, reason): (bool, Option<String>) = if disagreed {
                    let (emb_cat, emb_sim) = emb_hint.unwrap();
                    let llm_label = cat_display
                        .get(&out.category_id)
                        .cloned()
                        .unwrap_or_else(|| out.category_id.to_string());
                    let emb_label = cat_display
                        .get(&emb_cat)
                        .cloned()
                        .unwrap_or_else(|| emb_cat.to_string());
                    (
                        true,
                        Some(format!(
                            "LLM and embedding disagreed (LLM: {}, Embedding: {}, sim={:.2}): {}",
                            llm_label, emb_label, emb_sim, out.reason
                        )),
                    )
                } else if let Some(pred) = micro_predictions.get(&txn.id).filter(|pred| {
                    strong_disagreement(pred, out.category_id, config.review_confidence_threshold)
                }) {
                    let alternate = cat_display
                        .get(&pred.category_id)
                        .map_or("another category", String::as_str);
                    (
                        true,
                        Some(format!(
                            "The built-in classifier suggests {alternate}. Check the category."
                        )),
                    )
                } else if low_conf {
                    (
                        true,
                        Some(format!(
                            "Low LLM confidence ({:.2}): {}",
                            out.confidence, out.reason
                        )),
                    )
                } else {
                    (false, None)
                };

                write_auto_category(
                    db,
                    txn.id,
                    Some(out.category_id),
                    CategorySource::Llm,
                    out.confidence,
                    needs_review,
                    reason.as_deref(),
                )?;
                stats.llm_classified += 1;
                if needs_review {
                    stats.needs_review += 1;
                }
            } else if let Some(pred) = micro_predictions.remove(&txn.id) {
                let high_conf = pred.confidence >= config.review_confidence_threshold;
                let (needs_review, reason) = if high_conf {
                    (false, None)
                } else {
                    (
                        true,
                        Some(format!(
                            "In-app model suggestion ({:.0}%): {}",
                            pred.confidence * 100.0,
                            pred.reason
                        )),
                    )
                };
                write_auto_category(
                    db,
                    txn.id,
                    Some(pred.category_id),
                    CategorySource::Llm,
                    pred.confidence,
                    needs_review,
                    reason.as_deref(),
                )?;
                stats.in_app_model += 1;
                if needs_review {
                    stats.needs_review += 1;
                }
            } else {
                write_auto_category(
                    db,
                    txn.id,
                    None,
                    CategorySource::Uncategorized,
                    0.0,
                    true,
                    Some("Uncategorized — needs manual review"),
                )?;
                stats.uncategorized += 1;
                stats.needs_review += 1;
            }
        }
        sp.commit()?;
    }

    Ok(stats)
}

/// Persist an automatic categorization unless the user categorized the transaction meanwhile.
fn write_auto_category(
    db: &Database,
    txn_id: i64,
    category_id: Option<i64>,
    source: CategorySource,
    confidence: f32,
    needs_review: bool,
    review_reason: Option<&str>,
) -> Result<()> {
    db.conn().execute(
        "UPDATE transactions
         SET category_id = ?1, category_source = ?2, confidence = ?3,
             needs_review = ?4, review_reason = ?5
         WHERE id = ?6 AND category_source != 'user'",
        rusqlite::params![
            category_id,
            source.as_str(),
            confidence,
            needs_review as i64,
            review_reason,
            txn_id
        ],
    )?;
    Ok(())
}

fn collect_target_transactions(
    db: &Database,
    all_views: &[TransactionView],
    txn_ids: Option<&[i64]>,
) -> Result<Vec<Transaction>> {
    if let Some(ids) = txn_ids {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(ids.len());
        let by_id: HashMap<i64, &Transaction> =
            all_views.iter().map(|v| (v.txn.id, &v.txn)).collect();

        for &id in ids {
            if !seen.insert(id) {
                continue;
            }
            let txn_opt = if let Some(&t) = by_id.get(&id) {
                Some(t.clone())
            } else {
                db.get_transaction(id)?
            };
            if let Some(txn) = txn_opt {
                if txn.category_source != CategorySource::User {
                    out.push(txn);
                }
            }
        }
        Ok(out)
    } else {
        Ok(all_views
            .iter()
            .map(|v| &v.txn)
            .filter(|t| {
                t.category_source != CategorySource::User
                    && (t.category_id.is_none()
                        || t.category_source == CategorySource::Uncategorized)
            })
            .cloned()
            .collect())
    }
}

fn step1_clean_and_resolve_merchant(
    db: &Database,
    txn: &mut Transaction,
    merchants: &mut Vec<Merchant>,
    exact_merchants: &mut HashMap<String, usize>,
) -> Result<Option<Merchant>> {
    let hint = if !txn.clean_description.trim().is_empty()
        && txn.clean_description != txn.raw_description
    {
        Some(txn.clean_description.as_str())
    } else {
        None
    };

    let cleaned = cleaner::clean_description(&txn.raw_description, hint);
    let clean_name = if cleaned.canonical_merchant.trim().is_empty() {
        txn.raw_description.trim().to_string()
    } else {
        cleaned.canonical_merchant.clone()
    };
    let clean_desc = if cleaned.clean_description.trim().is_empty() {
        clean_name.clone()
    } else {
        cleaned.clean_description
    };

    if clean_name.is_empty() {
        txn.clean_description = clean_desc;
        return Ok(None);
    }

    let matched = exact_merchants
        .get(&cleaner::normalize_for_fuzzy(&clean_name))
        .map(|&index| &merchants[index])
        .or_else(|| cleaner::find_fuzzy_merchant_match(&clean_name, merchants));

    let merchant = if let Some(matched) = matched {
        let canonical = matched.canonical_name.clone();
        let already_known = clean_name.eq_ignore_ascii_case(&canonical)
            || matched
                .aliases
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&clean_name));
        if already_known {
            matched.clone()
        } else {
            let updated = db.upsert_merchant(&canonical, Some(&clean_name))?;
            replace_or_push_merchant(merchants, exact_merchants, &updated);
            updated
        }
    } else {
        let created = db.upsert_merchant(&clean_name, None)?;
        replace_or_push_merchant(merchants, exact_merchants, &created);
        created
    };

    db.update_transaction_merchant(txn.id, merchant.id, &clean_desc)?;
    txn.merchant_id = Some(merchant.id);
    txn.clean_description = clean_desc;
    Ok(Some(merchant))
}

fn index_merchant_names(index: &mut HashMap<String, usize>, position: usize, merchant: &Merchant) {
    for name in std::iter::once(&merchant.canonical_name).chain(&merchant.aliases) {
        let normalized = cleaner::normalize_for_fuzzy(name);
        if !normalized.is_empty() {
            // The existing matcher returns the first merchant with an exact match.
            let entry = index.entry(normalized).or_insert(position);
            *entry = (*entry).min(position);
        }
    }
}

fn replace_or_push_merchant(
    merchants: &mut Vec<Merchant>,
    exact_merchants: &mut HashMap<String, usize>,
    merchant: &Merchant,
) {
    let position = merchants
        .iter()
        .position(|existing| existing.id == merchant.id);
    let index = if let Some(position) = position {
        merchants[position] = merchant.clone();
        position
    } else {
        merchants.push(merchant.clone());
        merchants.len() - 1
    };
    index_merchant_names(exact_merchants, index, merchant);
}

fn embedding_hint_threshold(match_threshold: f32) -> f32 {
    (match_threshold - 0.20).max(0.55).min(match_threshold)
}

fn merchant_needs_embedding(
    m: &Merchant,
    involved_merchant_ids: &HashSet<i64>,
    backend_dim: Option<usize>,
) -> bool {
    let missing_or_stale = match &m.embedding {
        None => true,
        Some(emb) => emb.is_empty() || backend_dim.is_some_and(|dim| emb.len() != dim),
    };
    missing_or_stale && (m.default_category_id.is_some() || involved_merchant_ids.contains(&m.id))
}

fn compute_missing_merchant_embeddings(
    db: &Database,
    backend: &ActiveLlmBackend,
    merchants: &mut [Merchant],
    involved_merchant_ids: &HashSet<i64>,
) -> Result<()> {
    // Stored vectors from a different embedding model (e.g. Auto switching backends) have a
    // different dimension and would never match, so probe the active model once.
    let has_stored = merchants
        .iter()
        .any(|m| m.embedding.as_ref().is_some_and(|e| !e.is_empty()));
    let backend_dim = if has_stored {
        backend
            .embed("merchant")
            .ok()
            .map(|v| v.len())
            .filter(|&n| n > 0)
    } else {
        None
    };
    for m in merchants.iter_mut() {
        if !merchant_needs_embedding(m, involved_merchant_ids, backend_dim) {
            continue;
        }
        match backend.embed(&m.canonical_name) {
            Ok(vec) => {
                db.set_merchant_embedding(m.id, &vec)?;
                m.embedding = Some(vec);
            }
            Err(err) => {
                log::warn!(
                    "Stopping merchant embedding precomputation after error on '{}': {}",
                    m.canonical_name,
                    err
                );
                break;
            }
        }
    }
    Ok(())
}

fn format_location(txn: &Transaction) -> Option<String> {
    let parts: Vec<&str> = [
        txn.merchant_city.as_deref(),
        txn.merchant_province.as_deref(),
        txn.merchant_country.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .collect();

    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

type RecurrenceKey = String;
type RecurrenceEntry = (i64, NaiveDate, i64);

fn build_recurrence_index(
    views: &[TransactionView],
) -> HashMap<RecurrenceKey, Vec<RecurrenceEntry>> {
    let mut index: HashMap<RecurrenceKey, Vec<RecurrenceEntry>> = HashMap::new();
    for v in views {
        let key = recurrence_key(&v.txn);
        if !key.is_empty() {
            index
                .entry(key)
                .or_default()
                .push((v.txn.id, v.txn.txn_date, v.txn.amount_cents));
        }
    }
    index
}

fn recurrence_key(txn: &Transaction) -> String {
    if let Some(mid) = txn.merchant_id {
        format!("m:{}", mid)
    } else {
        let cleaned = txn.clean_description.trim().to_ascii_lowercase();
        if cleaned.is_empty() {
            String::new()
        } else {
            format!("d:{}", cleaned)
        }
    }
}

fn detect_recurring_hint(
    txn: &Transaction,
    index: &HashMap<RecurrenceKey, Vec<RecurrenceEntry>>,
) -> Option<String> {
    let key = recurrence_key(txn);
    let entries = index.get(&key)?;
    if entries.len() < 2 {
        return None;
    }

    let tol = (txn.amount_cents.saturating_abs() / 10).max(200);
    let d1 = txn.txn_date.day() as i32;
    let mut matching_months: HashSet<(i32, u32)> = HashSet::new();
    matching_months.insert((txn.txn_date.year(), txn.txn_date.month()));

    for &(other_id, other_date, other_amt) in entries {
        if other_id == txn.id {
            continue;
        }
        if other_amt.signum() != txn.amount_cents.signum() {
            continue;
        }
        if (other_amt - txn.amount_cents).saturating_abs() > tol {
            continue;
        }
        let d2 = other_date.day() as i32;
        let day_diff = (d1 - d2).abs();
        let monthly_day_match = day_diff <= 4 || (30 - day_diff).abs() <= 3;
        if monthly_day_match {
            matching_months.insert((other_date.year(), other_date.month()));
        }
    }

    if matching_months.len() >= 2 {
        Some(format!(
            "Recurring monthly pattern ({} months around day {}, ~{})",
            matching_months.len(),
            txn.txn_date.day(),
            format_cents(txn.amount_cents)
        ))
    } else {
        None
    }
}

fn strong_disagreement(pred: &MicroModelPrediction, category_id: i64, threshold: f32) -> bool {
    pred.confidence >= threshold.max(0.8) && pred.category_id != category_id
}

/// Check whether a GGUF/LLM model name refers to a tiny <=1.7B parameter model.
fn is_tiny_model_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for tag in ["0.5b", "0.6b", "360m", "1b", "1.5b", "1.7b"] {
        let mut search_from = 0;
        while let Some(rel_idx) = lower[search_from..].find(tag) {
            let start = search_from + rel_idx;
            let end = start + tag.len();
            let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
            search_from = start + 1;
        }
    }
    false
}

/// Cap effective batch size to 10 when running `llama.cpp` with a tiny model so small models
/// preserve structured-JSON accuracy and fast per-batch latency.
fn effective_llm_batch_size(config: &AppConfig, backend: &ActiveLlmBackend) -> usize {
    let base = config.llm_batch_size.clamp(1, 50);
    match backend {
        ActiveLlmBackend::LlamaCpp(c) if is_tiny_model_name(c.model_name()) => base.min(10),
        _ => base,
    }
}

/// Provide a concise raw-statement hint when `raw_description` adds useful tokens beyond
/// `clean_description` (e.g., `"APPLE.COM/BILL ITUNES"` vs `"Apple"`).
fn build_raw_hint(txn: &Transaction) -> Option<String> {
    let raw = txn.raw_description.trim();
    let clean = txn.clean_description.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case(clean) {
        return None;
    }

    let clean_tokens: HashSet<String> = clean
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|s| s.len() >= 3)
        .map(|s| s.to_ascii_lowercase())
        .collect();

    const NOISE_TOKENS: &[&str] = &[
        "pos",
        "purchase",
        "debit",
        "interac",
        "card",
        "inc",
        "ltd",
        "llc",
        "corp",
        "canada",
        "can",
        "usa",
        "vancouver",
        "toronto",
        "burnaby",
        "surrey",
        "richmond",
        "calgary",
        "edmonton",
        "montreal",
        "ottawa",
        "victoria",
        "mississauga",
        "coquitlam",
        "langley",
        "downtown",
        "north",
        "west",
    ];

    let has_extra_signal = raw
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|s| s.len() >= 3)
        .map(|s| s.to_ascii_lowercase())
        .any(|tok| !clean_tokens.contains(&tok) && !NOISE_TOKENS.contains(&tok.as_str()));

    if has_extra_signal {
        Some(raw.chars().take(120).collect())
    } else {
        None
    }
}

/// Curated Canadian cold-start few-shot anchor examples used to backfill tiny LLM prompts
/// whenever a user has fewer than 6 personal examples.
const COLD_START_FEW_SHOT_ANCHORS: &[(&str, &str, &str)] = &[
    ("Noode House", "-$21.50", "Food > Restaurants"),
    ("BC Liquor", "-$42.50", "Entertainment > Alcohol & Cannabis"),
    (
        "Value Buds Cannabis",
        "-$32.00",
        "Entertainment > Alcohol & Cannabis",
    ),
    ("Costco Gas", "-$78.40", "Transportation > Gas & Parking"),
    ("Costco", "-$184.20", "Shopping > General Shopping"),
    ("Amazon Prime", "-$11.19", "Entertainment > Subscriptions"),
    ("Amazon", "-$54.99", "Shopping > General Shopping"),
    ("Save-On-Foods", "-$94.20", "Food > Groceries"),
    ("JJ Bean Coffee", "-$6.25", "Food > Coffee & Cafes"),
    (
        "Pacific Dental Clinic",
        "-$245.00",
        "Health > Pharmacy & Medical",
    ),
    ("The Home Depot", "-$112.40", "Housing > Home Maintenance"),
    (
        "Wealthsimple TFSA",
        "-$500.00",
        "Savings > Investments & Contributions",
    ),
];

fn pick_few_shot_examples(
    batch_inputs: &[LlmClassifyInput],
    batch_txns: &[Transaction],
    learning_examples: &[LlmLearningExample],
    user_labelled: &[&TransactionView],
    merchants: &[Merchant],
    cat_display: &HashMap<i64, String>,
) -> Vec<FewShotExample> {
    let batch_names: Vec<String> = batch_inputs
        .iter()
        .map(|i| i.merchant.to_ascii_lowercase())
        .collect();
    let batch_amounts: Vec<f64> = batch_txns
        .iter()
        .map(|t| t.amount_cents.saturating_abs() as f64)
        .collect();

    // Tuple: (score, tie_breaker_id, merchant_name, amount_cents, category_id)
    let mut scored: Vec<(f64, i64, String, i64, i64)> = Vec::new();

    // 1. Explicitly recorded learning examples (highest priority boost: +0.35).
    for ex in learning_examples {
        let merch_name = if !ex.merchant_name.trim().is_empty() {
            ex.merchant_name.as_str()
        } else {
            ex.clean_description.as_str()
        };
        let merch_lower = merch_name.to_ascii_lowercase();
        let name_sim = batch_names
            .iter()
            .map(|bn| strsim::jaro_winkler(&merch_lower, bn))
            .fold(0.0_f64, f64::max);
        let amt_sim = if ex.amount_cents != 0 {
            let cand_amt = ex.amount_cents.saturating_abs() as f64;
            batch_amounts
                .iter()
                .map(|&ba| 1.0 / (1.0 + ((cand_amt - ba) / 2500.0).abs()))
                .fold(0.0_f64, f64::max)
        } else {
            0.5
        };
        let score = 0.35 + 0.65 * name_sim + 0.35 * amt_sim;
        scored.push((
            score,
            ex.id,
            merch_name.to_string(),
            ex.amount_cents,
            ex.corrected_category_id,
        ));
    }

    // 2. User-categorized transactions.
    for &view in user_labelled {
        let Some(cat_id) = view.txn.category_id else {
            continue;
        };
        let merch_name = view
            .merchant_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&view.txn.clean_description);
        let merch_lower = merch_name.to_ascii_lowercase();
        let cand_amt = view.txn.amount_cents.saturating_abs() as f64;

        let name_sim = batch_names
            .iter()
            .map(|bn| strsim::jaro_winkler(&merch_lower, bn))
            .fold(0.0_f64, f64::max);

        let amt_sim = batch_amounts
            .iter()
            .map(|&ba| 1.0 / (1.0 + ((cand_amt - ba) / 2500.0).abs()))
            .fold(0.0_f64, f64::max);

        let score = 0.65 * name_sim + 0.35 * amt_sim;
        scored.push((
            score,
            view.txn.id,
            merch_name.to_string(),
            view.txn.amount_cents,
            cat_id,
        ));
    }

    // 3. Merchant memory defaults (when user has established default categories).
    for m in merchants {
        let Some(cat_id) = m.default_category_id else {
            continue;
        };
        let merch_lower = m.canonical_name.to_ascii_lowercase();
        let name_sim = batch_names
            .iter()
            .map(|bn| strsim::jaro_winkler(&merch_lower, bn))
            .fold(0.0_f64, f64::max);
        let score = 0.55 * name_sim + 0.10;
        scored.push((score, m.id, m.canonical_name.clone(), 0, cat_id));
    }

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.cmp(&a.1))
    });

    let mut seen_pairs: HashSet<(String, i64)> = HashSet::new();
    let mut examples = Vec::with_capacity(16);

    for (_, _, merch_name, amount_cents, cat_id) in scored {
        let Some(cat_name) = cat_display.get(&cat_id).cloned() else {
            continue;
        };
        let dedup_key = (merch_name.to_ascii_lowercase(), cat_id);
        if !seen_pairs.insert(dedup_key) {
            continue;
        }
        let amount_cad = if amount_cents != 0 {
            format_cents(amount_cents)
        } else {
            "varies".to_string()
        };
        examples.push(FewShotExample {
            merchant: merch_name,
            amount_cad,
            category_id: cat_id,
            category_name: cat_name,
        });
        if examples.len() >= 16 {
            break;
        }
    }

    // 4. Cold-start backfill: when fewer than 6 user-provided examples exist, append curated
    //    Canadian anchor examples (resolved dynamically against live DB category IDs) up to 12.
    if examples.len() < 6 {
        let cat_path_to_id: HashMap<String, (i64, String)> = cat_display
            .iter()
            .map(|(&id, name)| (name.to_ascii_lowercase(), (id, name.clone())))
            .collect();

        for &(merchant, amount_cad, cat_path) in COLD_START_FEW_SHOT_ANCHORS {
            if examples.len() >= 12 {
                break;
            }
            let Some(&(cat_id, ref cat_name)) = cat_path_to_id.get(&cat_path.to_ascii_lowercase())
            else {
                continue;
            };
            let dedup_key = (merchant.to_ascii_lowercase(), cat_id);
            if !seen_pairs.insert(dedup_key) {
                continue;
            }
            examples.push(FewShotExample {
                merchant: merchant.to_string(),
                amount_cad: amount_cad.to_string(),
                category_id: cat_id,
                category_name: cat_name.clone(),
            });
        }
    }

    examples
}

fn pick_learned_corrections(
    batch_inputs: &[LlmClassifyInput],
    learning_examples: &[LlmLearningExample],
    cat_display: &HashMap<i64, String>,
) -> Vec<LearnedCorrection> {
    if learning_examples.is_empty() {
        return Vec::new();
    }

    let batch_names: Vec<String> = batch_inputs
        .iter()
        .map(|i| i.merchant.to_ascii_lowercase())
        .collect();

    let mut scored: Vec<(f64, i64, &LlmLearningExample)> = learning_examples
        .iter()
        .map(|ex| {
            let merch_lower = ex.merchant_name.to_ascii_lowercase();
            let name_sim = batch_names
                .iter()
                .map(|bn| strsim::jaro_winkler(&merch_lower, bn))
                .fold(0.0_f64, f64::max);
            let correction_bonus = match ex.predicted_category_id {
                Some(pred) if pred != ex.corrected_category_id => 0.30,
                _ => 0.0,
            };
            (name_sim + correction_bonus, ex.id, ex)
        })
        .collect();

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.cmp(&a.1))
    });

    let mut seen_merchants: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(12);

    for (_, _, ex) in scored {
        let Some(correct_category_name) = cat_display.get(&ex.corrected_category_id).cloned()
        else {
            continue;
        };
        if !seen_merchants.insert(ex.merchant_name.to_ascii_lowercase()) {
            continue;
        }
        let wrong_category = ex
            .predicted_category_id
            .filter(|&pid| pid != ex.corrected_category_id)
            .and_then(|pid| cat_display.get(&pid).cloned());
        out.push(LearnedCorrection {
            merchant: ex.merchant_name.clone(),
            wrong_category,
            correct_category_id: ex.corrected_category_id,
            correct_category_name,
        });
        if out.len() >= 12 {
            break;
        }
    }

    out
}

/// Evaluation harness to measure categorization accuracy and cascade source shares
/// on a labelled dataset of transactions.
pub fn evaluate_labelled_set(
    db: &Database,
    config: &AppConfig,
    samples: &[LabelledSample],
    use_ollama: bool,
) -> Result<AccuracyReport> {
    if samples.is_empty() {
        return Ok(AccuracyReport {
            total: 0,
            correct: 0,
            accuracy: 0.0,
            per_category: Vec::new(),
            cascade_shares: CascadeStats::default(),
        });
    }

    // Benchmark runs never persist: the savepoint is rolled back when this guard drops.
    let _eval_sandbox = SavepointGuard::begin(db, "lfm_eval")?;
    let eval_acc = db.upsert_account(
        "Evaluation",
        AccountType::CreditCard,
        "9999",
        Some("Eval Harness Card"),
        "CAD",
    )?;
    let synthetic_date = NaiveDate::from_ymd_opt(2025, 6, 15).unwrap();
    let mut inserted_ids = Vec::with_capacity(samples.len());

    for sample in samples {
        let fp = format!("eval-{}", uuid::Uuid::new_v4());
        let id = db
            .insert_transaction_dedup(&NewTransaction {
                account_id: eval_acc.id,
                statement_id: None,
                txn_date: synthetic_date,
                post_date: None,
                amount_cents: sample.amount_cents,
                raw_description: sample.raw_description.clone(),
                clean_description: sample.raw_description.clone(),
                merchant_id: None,
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint: fp,
                reference: None,
                fx_amount: None,
                fx_currency: None,
                source_page: None,
                source_line: None,
                merchant_city: sample.merchant_city.clone(),
                merchant_province: None,
                merchant_country: None,
            })?
            .expect("UUID fingerprint must be unique");
        inserted_ids.push(id);
    }

    let cascade_shares = run_categorization_cascade(db, config, Some(&inserted_ids), use_ollama)?;
    let cat_display = db.category_display_map()?;

    let mut total = 0_usize;
    let mut correct = 0_usize;
    let mut per_cat_counts: HashMap<String, (usize, usize)> = HashMap::new();

    for (sample, &txn_id) in samples.iter().zip(inserted_ids.iter()) {
        total += 1;
        let predicted = db
            .get_transaction(txn_id)?
            .and_then(|t| t.category_id)
            .and_then(|cid| cat_display.get(&cid).cloned())
            .unwrap_or_else(|| "Uncategorized".to_string());

        let is_correct = category_matches(&predicted, &sample.expected_category);
        if is_correct {
            correct += 1;
        }

        let entry = per_cat_counts
            .entry(sample.expected_category.clone())
            .or_insert((0, 0));
        entry.0 += 1;
        if is_correct {
            entry.1 += 1;
        }
    }

    let mut per_category: Vec<(String, usize, usize, f64)> = per_cat_counts
        .into_iter()
        .map(|(cat, (cat_total, cat_correct))| {
            let acc = if cat_total > 0 {
                cat_correct as f64 / cat_total as f64
            } else {
                0.0
            };
            (cat, cat_total, cat_correct, acc)
        })
        .collect();
    per_category.sort_by(|a, b| a.0.cmp(&b.0));

    let accuracy = if total > 0 {
        correct as f64 / total as f64
    } else {
        0.0
    };

    Ok(AccuracyReport {
        total,
        correct,
        accuracy,
        per_category,
        cascade_shares,
    })
}

fn category_matches(predicted: &str, expected: &str) -> bool {
    if predicted.eq_ignore_ascii_case(expected.trim()) {
        return true;
    }
    if !expected.contains('>') {
        if let Some((_, leaf)) = predicted.split_once('>') {
            return leaf.trim().eq_ignore_ascii_case(expected.trim());
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::RuleMatchType;

    #[allow(clippy::too_many_arguments)]
    fn insert_test_txn(
        db: &Database,
        account_id: i64,
        date: NaiveDate,
        amount_cents: i64,
        raw: &str,
        clean: &str,
        source: CategorySource,
        category_id: Option<i64>,
        fp: &str,
    ) -> i64 {
        db.insert_transaction_dedup(&NewTransaction {
            account_id,
            statement_id: None,
            txn_date: date,
            post_date: None,
            amount_cents,
            raw_description: raw.to_string(),
            clean_description: clean.to_string(),
            merchant_id: None,
            category_id,
            category_source: source,
            confidence: if source == CategorySource::User {
                1.0
            } else {
                0.0
            },
            transfer_group_id: None,
            fingerprint: fp.to_string(),
            reference: None,
            fx_amount: None,
            fx_currency: None,
            source_page: None,
            source_line: None,
            merchant_city: Some("Vancouver".to_string()),
            merchant_province: Some("BC".to_string()),
            merchant_country: Some("CA".to_string()),
        })
        .unwrap()
        .unwrap()
    }

    #[test]
    fn explicit_reclassification_includes_categorized_non_user_transactions() {
        let db = Database::open_in_memory().unwrap();
        let account = db
            .upsert_account("RBC", AccountType::CreditCard, "1234", None, "CAD")
            .unwrap();
        let category = db
            .find_category_by_path("Transfers > Account Transfer")
            .unwrap()
            .unwrap();
        let txn_id = insert_test_txn(
            &db,
            account.id,
            NaiveDate::from_ymd_opt(2026, 12, 23).unwrap(),
            -61264,
            "FOREIGN CURRENCY TRANSACTION",
            "Foreign Currency Transaction",
            CategorySource::Llm,
            Some(category.id),
            "fp-explicit-review-reclassification",
        );
        let views = db
            .query_transactions(&TransactionFilter::default())
            .unwrap();

        assert!(collect_target_transactions(&db, &views, None)
            .unwrap()
            .is_empty());
        let targeted = collect_target_transactions(&db, &views, Some(&[txn_id])).unwrap();
        assert_eq!(targeted.len(), 1);
        assert_eq!(targeted[0].id, txn_id);
    }

    #[test]
    fn cascade_without_ollama_runs_deterministic_tiers_and_review_queue() {
        let db = Database::open_in_memory().unwrap();
        let cfg = AppConfig::default();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();

        let restaurants_cat = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        let fitness_cat = db
            .find_category_by_path("Health > Fitness & Wellness")
            .unwrap()
            .unwrap();

        // 1. User rule override for Starbucks -> Food > Restaurants (overrides builtin Coffee & Cafes)
        db.upsert_user_rule(
            "Starbucks",
            RuleMatchType::Merchant,
            None,
            None,
            None,
            restaurants_cat.id,
            120,
            "user",
        )
        .unwrap();

        // 2. Merchant memory for "Jerusalem Shawarma" -> Food > Restaurants
        let shawarma_m = db.upsert_merchant("Jerusalem Shawarma", None).unwrap();
        db.set_merchant_default_category(shawarma_m.id, restaurants_cat.id)
            .unwrap();

        let d = NaiveDate::from_ymd_opt(2025, 6, 10).unwrap();

        // Should hit user rule
        let t_user_rule = insert_test_txn(
            &db,
            acc.id,
            d,
            -575,
            "STARBUCKS #1234 VANCOUVER BC",
            "STARBUCKS #1234 VANCOUVER BC",
            CategorySource::Uncategorized,
            None,
            "fp-cascade-1",
        );

        // Should hit merchant memory
        let t_merch_mem = insert_test_txn(
            &db,
            acc.id,
            d,
            -1850,
            "TST-JERUSALEM SHAWARMA",
            "TST-JERUSALEM SHAWARMA",
            CategorySource::Uncategorized,
            None,
            "fp-cascade-2",
        );

        // Should hit built-in rule (Amazon -> Shopping > General Shopping)
        let t_builtin = insert_test_txn(
            &db,
            acc.id,
            d,
            -4299,
            "AMZN MKTP CA*NA0NS7GC1",
            "AMZN MKTP CA*NA0NS7GC1",
            CategorySource::Uncategorized,
            None,
            "fp-cascade-3",
        );

        // Should remain uncategorized & routed to needs_review when use_ollama = false
        let t_unknown = insert_test_txn(
            &db,
            acc.id,
            d,
            -9500,
            "SP MYSTERY BOUTIQUE VANCOUVER BC",
            "SP MYSTERY BOUTIQUE VANCOUVER BC",
            CategorySource::Uncategorized,
            None,
            "fp-cascade-4",
        );

        // Existing user-categorized row must NOT be overwritten
        let t_user_manual = insert_test_txn(
            &db,
            acc.id,
            d,
            -6000,
            "EQUINOX CLUB",
            "Equinox Club",
            CategorySource::User,
            Some(fitness_cat.id),
            "fp-cascade-5",
        );

        let stats = run_categorization_cascade(&db, &cfg, None, false).unwrap();
        assert_eq!(stats.total, 4);
        assert_eq!(stats.user_rule, 1);
        assert_eq!(stats.merchant_memory, 1);
        assert_eq!(stats.builtin_rule, 1);
        assert_eq!(stats.uncategorized, 1);
        assert_eq!(stats.needs_review, 1);
        assert!(!stats.ollama_available);

        let r1 = db.get_transaction(t_user_rule).unwrap().unwrap();
        assert_eq!(r1.category_id, Some(restaurants_cat.id));
        assert_eq!(r1.category_source, CategorySource::Rule);
        assert_eq!(r1.clean_description, "Starbucks");
        assert!(!r1.needs_review);

        let r2 = db.get_transaction(t_merch_mem).unwrap().unwrap();
        assert_eq!(r2.category_id, Some(restaurants_cat.id));
        assert_eq!(r2.category_source, CategorySource::MerchantMemory);
        assert_eq!(r2.clean_description, "Jerusalem Shawarma");

        let r3 = db.get_transaction(t_builtin).unwrap().unwrap();
        let gen_shop = db
            .find_category_by_path("Shopping > General Shopping")
            .unwrap()
            .unwrap();
        assert_eq!(r3.category_id, Some(gen_shop.id));
        assert_eq!(r3.category_source, CategorySource::Rule);
        assert_eq!(r3.clean_description, "Amazon");

        let r4 = db.get_transaction(t_unknown).unwrap().unwrap();
        assert_eq!(r4.category_id, None);
        assert_eq!(r4.category_source, CategorySource::Uncategorized);
        assert!(r4.needs_review);
        assert_eq!(r4.clean_description, "Mystery Boutique");

        let r5 = db.get_transaction(t_user_manual).unwrap().unwrap();
        assert_eq!(r5.category_id, Some(fitness_cat.id));
        assert_eq!(r5.category_source, CategorySource::User);

        // Even if txn_ids explicitly includes a User-categorized row, User choice is preserved.
        let rerun_stats =
            run_categorization_cascade(&db, &cfg, Some(&[t_user_manual]), false).unwrap();
        assert_eq!(rerun_stats.total, 0);
        assert_eq!(
            db.get_transaction(t_user_manual)
                .unwrap()
                .unwrap()
                .category_id,
            Some(fitness_cat.id)
        );
    }

    #[test]
    fn recurring_hint_and_few_shot_selection_work() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "4321", None, "CAD")
            .unwrap();
        let sub_cat = db
            .find_category_by_path("Entertainment > Subscriptions")
            .unwrap()
            .unwrap();

        let t1_id = insert_test_txn(
            &db,
            acc.id,
            NaiveDate::from_ymd_opt(2025, 4, 15).unwrap(),
            -1699,
            "CUSTOM STREAMING CO",
            "Custom Streaming Co",
            CategorySource::User,
            Some(sub_cat.id),
            "fp-rec-1",
        );
        let m = db.upsert_merchant("Custom Streaming Co", None).unwrap();
        db.update_transaction_merchant(t1_id, m.id, "Custom Streaming Co")
            .unwrap();

        let t2_id = insert_test_txn(
            &db,
            acc.id,
            NaiveDate::from_ymd_opt(2025, 5, 16).unwrap(),
            -1699,
            "CUSTOM STREAMING CO",
            "Custom Streaming Co",
            CategorySource::Uncategorized,
            None,
            "fp-rec-2",
        );
        db.update_transaction_merchant(t2_id, m.id, "Custom Streaming Co")
            .unwrap();

        let views = db
            .query_transactions(&TransactionFilter::default())
            .unwrap();
        let idx = build_recurrence_index(&views);
        let t2 = db.get_transaction(t2_id).unwrap().unwrap();
        let hint = detect_recurring_hint(&t2, &idx).unwrap();
        assert!(hint.contains("Recurring monthly pattern"));
        assert!(hint.contains("2 months"));

        let cat_display = db.category_display_map().unwrap();
        let user_views: Vec<&TransactionView> = views
            .iter()
            .filter(|v| v.txn.category_source == CategorySource::User)
            .collect();
        let batch_inputs = vec![LlmClassifyInput {
            txn_id: t2.id,
            merchant: t2.clean_description.clone(),
            raw_hint: None,
            amount_cad: format_cents(t2.amount_cents),
            date: "2025-05-16".into(),
            location: None,
            recurring_hint: Some(hint),
        }];
        let examples =
            pick_few_shot_examples(&batch_inputs, &[t2], &[], &user_views, &[], &cat_display);
        assert_eq!(examples.len(), 12);
        assert_eq!(examples[0].merchant, "Custom Streaming Co");
        assert_eq!(examples[0].category_id, sub_cat.id);
        assert!(examples.iter().any(|e| e.merchant == "Noode House"));
        assert!(examples.iter().any(|e| e.merchant == "Costco Gas"));
    }

    #[test]
    fn evaluate_labelled_set_computes_accuracy_and_shares() {
        let db = Database::open_in_memory().unwrap();
        let cfg = AppConfig::default();

        let samples = vec![
            LabelledSample {
                raw_description: "DOORDASHKAMURASUSHI DOWNTOWN TORONT".into(),
                amount_cents: -3450,
                merchant_city: Some("Toronto".into()),
                expected_category: "Food > Fast Food & Delivery".into(),
            },
            LabelledSample {
                raw_description: "AMZN MKTP CA*NA0NS7GC1".into(),
                amount_cents: -5999,
                merchant_city: None,
                expected_category: "Shopping > General Shopping".into(),
            },
            LabelledSample {
                raw_description: "UBER *TRIP HELP.UBER.COM".into(),
                amount_cents: -2210,
                merchant_city: Some("Vancouver".into()),
                expected_category: "Transportation > Rideshare".into(),
            },
            LabelledSample {
                raw_description: "BC LIQUOR #123 VANCOUVER".into(),
                amount_cents: -2890,
                merchant_city: Some("Vancouver".into()),
                expected_category: "Entertainment > Alcohol & Cannabis".into(),
            },
            LabelledSample {
                raw_description: "SOME UNKNOWN LOCAL ZYXW".into(),
                amount_cents: -1200,
                merchant_city: Some("Vancouver".into()),
                expected_category: "Food > Groceries".into(),
            },
        ];

        let report = evaluate_labelled_set(&db, &cfg, &samples, false).unwrap();
        assert_eq!(report.total, 5);
        assert_eq!(report.correct, 4);
        assert!((report.accuracy - 0.8).abs() < 1e-6);
        assert_eq!(report.cascade_shares.builtin_rule, 4);
        assert_eq!(report.cascade_shares.uncategorized, 1);
        assert_eq!(report.cascade_shares.needs_review, 1);
    }

    #[test]
    fn bc_liquor_bc_cannabis_and_noode_house_classify_accurately() {
        let db = Database::open_in_memory().unwrap();
        let cfg = AppConfig::default();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let d = NaiveDate::from_ymd_opt(2025, 6, 15).unwrap();

        let t_liquor = insert_test_txn(
            &db,
            acc.id,
            d,
            -4250,
            "BC LIQUOR #105 VANCOUVER",
            "BC LIQUOR #105 VANCOUVER",
            CategorySource::Uncategorized,
            None,
            "fp-alc-1",
        );
        let t_cannabis = insert_test_txn(
            &db,
            acc.id,
            d,
            -3500,
            "BC CANNABIS STORE VANCOUVER",
            "BC CANNABIS STORE VANCOUVER",
            CategorySource::Uncategorized,
            None,
            "fp-alc-2",
        );
        let t_noode = insert_test_txn(
            &db,
            acc.id,
            d,
            -2150,
            "NOODE HOUSE VANCOUVER",
            "NOODE HOUSE VANCOUVER",
            CategorySource::Uncategorized,
            None,
            "fp-noode-1",
        );
        // Also test a typo not covered by an exact built-in rule (hits Step 3b fuzzy keyword)
        let t_typo = insert_test_txn(
            &db,
            acc.id,
            d,
            -1990,
            "GOLDEN RAMNE HOUSE VANCOUVER",
            "GOLDEN RAMNE HOUSE VANCOUVER",
            CategorySource::Uncategorized,
            None,
            "fp-typo-1",
        );

        let mut progress_phases: Vec<String> = Vec::new();
        let stats = run_categorization_cascade_with_progress(&db, &cfg, None, false, |p| {
            progress_phases.push(p.phase);
        })
        .unwrap();

        assert_eq!(stats.total, 4);
        assert!(stats.fuzzy_keyword >= 1);
        assert!(progress_phases.contains(&"deterministic".to_string()));

        let alc_cat = db
            .find_category_by_path("Entertainment > Alcohol & Cannabis")
            .unwrap()
            .unwrap();
        let rest_cat = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();

        assert_eq!(
            db.get_transaction(t_liquor).unwrap().unwrap().category_id,
            Some(alc_cat.id)
        );
        assert_eq!(
            db.get_transaction(t_cannabis).unwrap().unwrap().category_id,
            Some(alc_cat.id)
        );
        assert_eq!(
            db.get_transaction(t_noode).unwrap().unwrap().category_id,
            Some(rest_cat.id)
        );
        assert_eq!(
            db.get_transaction(t_typo).unwrap().unwrap().category_id,
            Some(rest_cat.id)
        );
    }

    #[test]
    fn user_classification_learning_flows_into_few_shot_and_micro_model_cascade() {
        let db = Database::open_in_memory().unwrap();
        let cfg = AppConfig::default();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let fit_cat = db
            .find_category_by_path("Health > Fitness & Wellness")
            .unwrap()
            .unwrap();
        let shop_cat = db
            .find_category_by_path("Shopping > General Shopping")
            .unwrap()
            .unwrap();
        let d = NaiveDate::from_ymd_opt(2025, 6, 15).unwrap();

        // User corrects two bouldering transactions from Shopping -> Fitness & Wellness.
        let m1 = db.upsert_merchant("Hive Bouldering", None).unwrap();
        let t1 = insert_test_txn(
            &db,
            acc.id,
            d,
            -2900,
            "HIVE BOULDERING VANCOUVER",
            "Hive Bouldering",
            CategorySource::Llm,
            Some(shop_cat.id),
            "fp-lrn-1",
        );
        db.update_transaction_merchant(t1, m1.id, "Hive Bouldering")
            .unwrap();
        db.record_user_classification(t1, Some(fit_cat.id), "review_queue")
            .unwrap();

        let m2 = db.upsert_merchant("Base5 Bouldering", None).unwrap();
        let t2 = insert_test_txn(
            &db,
            acc.id,
            d,
            -3100,
            "BASE5 BOULDERING COQUITLAM",
            "Base5 Bouldering",
            CategorySource::Uncategorized,
            None,
            "fp-lrn-2",
        );
        db.update_transaction_merchant(t2, m2.id, "Base5 Bouldering")
            .unwrap();
        db.record_user_classification(t2, Some(fit_cat.id), "user")
            .unwrap();

        // Unseen merchant sharing the learned "Bouldering" concept (not in built-in rules!).
        let t_unseen = insert_test_txn(
            &db,
            acc.id,
            d,
            -2800,
            "NORTHSHORE BOULDERING CENTRE",
            "NORTHSHORE BOULDERING CENTRE",
            CategorySource::Uncategorized,
            None,
            "fp-lrn-3",
        );

        // Verify pick_few_shot_examples & pick_learned_corrections surface learned examples.
        let cat_display = db.category_display_map().unwrap();
        let learned = db.list_learning_examples(50).unwrap();
        let unseen_txn = db.get_transaction(t_unseen).unwrap().unwrap();
        let batch_inputs = vec![LlmClassifyInput {
            txn_id: unseen_txn.id,
            merchant: "Northshore Bouldering Centre".into(),
            raw_hint: None,
            amount_cad: format_cents(unseen_txn.amount_cents),
            date: "2025-06-15".into(),
            location: None,
            recurring_hint: None,
        }];
        let few_shots = pick_few_shot_examples(
            &batch_inputs,
            &[unseen_txn],
            &learned,
            &[],
            &[],
            &cat_display,
        );
        assert!(few_shots.iter().any(|e| e.merchant == "Hive Bouldering"));
        let corrections = pick_learned_corrections(&batch_inputs, &learned, &cat_display);
        assert!(corrections.iter().any(|c| {
            c.merchant == "Hive Bouldering"
                && c.wrong_category.as_deref() == Some("Shopping > General Shopping")
                && c.correct_category_id == fit_cat.id
        }));

        // Run cascade offline (use_ollama = false) -> InAppMicroModel classifies unseen bouldering!
        let stats = run_categorization_cascade(&db, &cfg, Some(&[t_unseen]), false).unwrap();
        assert_eq!(stats.in_app_model, 1);
        let classified = db.get_transaction(t_unseen).unwrap().unwrap();
        assert_eq!(classified.category_id, Some(fit_cat.id));
    }

    #[test]
    fn cascade_rejects_non_loopback_ollama_when_enabled() {
        let db = Database::open_in_memory().unwrap();
        let cfg = AppConfig {
            ollama_url: "https://remote-llm.example.com".into(),
            allow_non_loopback_ollama: false,
            ..Default::default()
        };

        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        insert_test_txn(
            &db,
            acc.id,
            NaiveDate::from_ymd_opt(2025, 6, 10).unwrap(),
            -1500,
            "UNKNOWN LOCAL SHOP",
            "UNKNOWN LOCAL SHOP",
            CategorySource::Uncategorized,
            None,
            "fp-sec-1",
        );

        let err = run_categorization_cascade(&db, &cfg, None, true).unwrap_err();
        assert!(matches!(err, crate::error::FinanceError::Security(_)));
    }

    #[test]
    fn tiny_model_batch_cap_raw_hint_and_cold_start_anchors_work() {
        assert!(is_tiny_model_name("qwen2.5-1.5b-instruct-q4_k_m.gguf"));
        assert!(is_tiny_model_name("Qwen3-1.7B-Q4_K_M.gguf"));
        assert!(is_tiny_model_name("Llama-3.2-1B-Instruct-Q4_K_M.gguf"));
        assert!(is_tiny_model_name("SmolLM2-360M-Instruct-Q4_K_M.gguf"));
        assert!(is_tiny_model_name("qwen2.5-0.5b-instruct.gguf"));
        assert!(is_tiny_model_name("Qwen3-0.6B-Q4_K_M.gguf"));
        assert!(!is_tiny_model_name("qwen2.5-3b-instruct-q4_k_m.gguf"));
        assert!(!is_tiny_model_name("llama-3.2-11b-instruct.gguf"));

        let cfg = AppConfig {
            llm_batch_size: 25,
            ..Default::default()
        };
        let tiny_client = LlamaOpenAiClient::new(
            "http://127.0.0.1:11435",
            Some("qwen2.5-1.5b-instruct-q4_k_m.gguf".into()),
            30,
        )
        .unwrap();
        let larger_client = LlamaOpenAiClient::new(
            "http://127.0.0.1:11435",
            Some("qwen2.5-3b-instruct-q4_k_m.gguf".into()),
            30,
        )
        .unwrap();
        assert_eq!(
            effective_llm_batch_size(&cfg, &ActiveLlmBackend::LlamaCpp(tiny_client)),
            10
        );
        assert_eq!(
            effective_llm_batch_size(&cfg, &ActiveLlmBackend::LlamaCpp(larger_client)),
            25
        );

        let db = Database::open_in_memory().unwrap();
        let cat_display = db.category_display_map().unwrap();
        let empty_user_few_shots = pick_few_shot_examples(&[], &[], &[], &[], &[], &cat_display);
        assert_eq!(empty_user_few_shots.len(), 12);
        assert!(empty_user_few_shots
            .iter()
            .any(|e| e.merchant == "Noode House"));
        assert!(empty_user_few_shots
            .iter()
            .any(|e| e.merchant == "BC Liquor"));
        assert!(empty_user_few_shots
            .iter()
            .any(|e| e.merchant == "Value Buds Cannabis"));
        assert!(empty_user_few_shots
            .iter()
            .any(|e| e.merchant == "Amazon Prime"));

        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let d = NaiveDate::from_ymd_opt(2025, 6, 15).unwrap();
        let t_with_extra_id = insert_test_txn(
            &db,
            acc.id,
            d,
            -1499,
            "APPLE.COM/BILL ITUNES",
            "Apple",
            CategorySource::Uncategorized,
            None,
            "fp-hint-1",
        );
        let t_with_extra = db.get_transaction(t_with_extra_id).unwrap().unwrap();
        assert_eq!(
            build_raw_hint(&t_with_extra).as_deref(),
            Some("APPLE.COM/BILL ITUNES")
        );

        let t_same_id = insert_test_txn(
            &db,
            acc.id,
            d,
            -550,
            "STARBUCKS #1234 VANCOUVER BC",
            "Starbucks",
            CategorySource::Uncategorized,
            None,
            "fp-hint-2",
        );
        let t_same = db.get_transaction(t_same_id).unwrap().unwrap();
        assert_eq!(build_raw_hint(&t_same), None);
    }

    #[test]
    fn cascade_never_overwrites_user_category_set_while_running() {
        let db = Database::open_in_memory().unwrap();
        let cfg = AppConfig::default();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let user_cat = db
            .find_category_by_path("Housing > Utilities")
            .unwrap()
            .unwrap();
        let d = NaiveDate::from_ymd_opt(2025, 6, 10).unwrap();
        let t_rule = insert_test_txn(
            &db,
            acc.id,
            d,
            -575,
            "STARBUCKS #1234 VANCOUVER BC",
            "STARBUCKS #1234 VANCOUVER BC",
            CategorySource::Uncategorized,
            None,
            "fp-race-1",
        );
        let t_unknown = insert_test_txn(
            &db,
            acc.id,
            d,
            -1234,
            "ZXQV PLORT 77",
            "ZXQV PLORT 77",
            CategorySource::Uncategorized,
            None,
            "fp-race-2",
        );

        run_categorization_cascade_with_progress(&db, &cfg, None, false, |p| {
            if p.phase == "deterministic" && p.current == 0 {
                for id in [t_rule, t_unknown] {
                    db.update_transaction_category(
                        id,
                        Some(user_cat.id),
                        CategorySource::User,
                        1.0,
                        false,
                        None,
                    )
                    .unwrap();
                }
            }
        })
        .unwrap();

        for id in [t_rule, t_unknown] {
            let t = db.get_transaction(id).unwrap().unwrap();
            assert_eq!(t.category_source, CategorySource::User);
            assert_eq!(t.category_id, Some(user_cat.id));
            assert!(!t.needs_review);
        }
    }

    #[test]
    fn evaluate_labelled_set_leaves_ledger_untouched() {
        let db = Database::open_in_memory().unwrap();
        let cfg = AppConfig::default();
        let accounts_before = db.list_accounts().unwrap().len();
        let merchants_before = db.list_merchants().unwrap().len();
        let samples = vec![LabelledSample {
            raw_description: "STARBUCKS #1234 VANCOUVER BC".into(),
            amount_cents: -575,
            merchant_city: None,
            expected_category: "Food > Coffee & Cafes".into(),
        }];
        let report = evaluate_labelled_set(&db, &cfg, &samples, false).unwrap();
        assert_eq!(report.total, 1);
        assert_eq!(report.correct, 1);
        assert_eq!(db.list_accounts().unwrap().len(), accounts_before);
        assert_eq!(db.list_merchants().unwrap().len(), merchants_before);
        assert!(db
            .query_transactions(&TransactionFilter::default())
            .unwrap()
            .is_empty());
    }

    #[test]
    fn only_confident_conflicts_with_the_local_model_require_extra_review() {
        let mut pred = MicroModelPrediction {
            category_id: 1,
            confidence: 0.85,
            reason: String::new(),
        };
        assert!(!strong_disagreement(&pred, 1, 0.7));
        assert!(strong_disagreement(&pred, 2, 0.7));
        assert!(!strong_disagreement(&pred, 2, 0.9));
        pred.confidence = 0.65;
        assert!(!strong_disagreement(&pred, 2, 0.5));
    }

    #[test]
    fn disagreement_threshold_never_panics_on_low_or_invalid_config() {
        assert!((embedding_hint_threshold(0.85) - 0.65).abs() < 1e-6);
        assert!((embedding_hint_threshold(0.70) - 0.55).abs() < 1e-6);
        assert_eq!(embedding_hint_threshold(0.40), 0.40);
        assert!(embedding_hint_threshold(f32::NAN).is_finite());
    }

    #[test]
    fn stale_embeddings_from_other_models_are_recomputed() {
        let m = |emb: Option<Vec<f32>>| Merchant {
            id: 1,
            canonical_name: "Sushi Place".into(),
            aliases: vec![],
            default_category_id: Some(1),
            embedding: emb,
        };
        let involved = HashSet::new();
        assert!(merchant_needs_embedding(&m(None), &involved, Some(3)));
        assert!(!merchant_needs_embedding(
            &m(Some(vec![1.0, 0.0, 0.0])),
            &involved,
            Some(3)
        ));
        assert!(merchant_needs_embedding(
            &m(Some(vec![1.0, 0.0])),
            &involved,
            Some(3)
        ));
        assert!(merchant_needs_embedding(&m(Some(vec![])), &involved, None));
        assert!(!merchant_needs_embedding(
            &m(Some(vec![1.0, 0.0])),
            &involved,
            None
        ));
    }

    #[test]
    fn few_shot_and_corrections_skip_unknown_categories() {
        let db = Database::open_in_memory().unwrap();
        let cat_display = db.category_display_map().unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap()
            .id;
        let missing = cat_display.keys().max().unwrap() + 1000;
        let now = chrono::Utc::now();
        let ex = |id: i64, cat: i64| LlmLearningExample {
            id,
            merchant_name: format!("Corner Store {}", id),
            raw_description: "CORNER STORE".into(),
            clean_description: "Corner Store".into(),
            amount_cents: -1200,
            predicted_category_id: None,
            corrected_category_id: cat,
            source: "test".into(),
            created_at: now,
            updated_at: now,
        };
        let learning = vec![ex(1, missing), ex(2, groceries)];
        let inputs = vec![LlmClassifyInput {
            txn_id: 9,
            merchant: "Corner Store".into(),
            raw_hint: None,
            amount_cad: "-$12.00".into(),
            date: "2025-06-15".into(),
            location: None,
            recurring_hint: None,
        }];
        let shots = pick_few_shot_examples(&inputs, &[], &learning, &[], &[], &cat_display);
        assert!(shots
            .iter()
            .all(|e| cat_display.contains_key(&e.category_id)));
        assert!(shots.iter().any(|e| e.category_id == groceries));
        let corrections = pick_learned_corrections(&inputs, &learning, &cat_display);
        assert_eq!(corrections.len(), 1);
        assert_eq!(corrections[0].correct_category_id, groceries);
    }
}

use thiserror::Error;

#[derive(Debug, Error)]
pub enum FinanceError {
    #[error("Database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("Migration error: {0}")]
    Migration(#[from] rusqlite_migration::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("CSV parse error: {0}")]
    Csv(#[from] csv::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Regex error: {0}")]
    Regex(#[from] regex::Error),

    #[error("Crypto / encryption error: {0}")]
    Crypto(String),

    #[error("Security policy violation: {0}")]
    Security(String),

    #[error("Parser error: {0}")]
    Parse(String),

    #[error("Reconciliation error: {0}")]
    Reconciliation(String),

    #[error("Ollama client error: {0}")]
    Ollama(String),

    #[error("Validation error: {0}")]
    Validation(String),

    #[error("Not found: {0}")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, FinanceError>;

use crate::models::Merchant;
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanedMerchant {
    pub clean_description: String,
    pub canonical_merchant: String,
}

static RE_MULTI_SPACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static RE_URL: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:https?://\S+|www\.\S+|help\.[a-z0-9.-]+\.[a-z]{2,})").unwrap()
});
static RE_REF_WITH_STAR: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:\s*\*[a-z0-9]*\d[a-z0-9]*|\s+(?:ca|us|com)\*[a-z0-9]{4,})\b").unwrap()
});
static RE_POSTAL_CODE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b[a-z]\d[a-z]\s*\d[a-z]\d\s*$").unwrap());
static RE_PHONE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b(?:1[-.\s]?)?\d{3}[-.\s]?\d{3}[-.\s]?\d{4}\s*$").unwrap());
static RE_STORE_NUM: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:\s*#\s*\d+[a-z0-9-]*|\b(?:store|str|no\.?|unit|ste|branch|loc)\s*#?\s*\d+[a-z]?)\b").unwrap()
});
static RE_TRAILING_DIGITS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+\d{4,}\s*$").unwrap());
static RE_TRAILING_PUNCT: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\s*,\-/:;]+$").unwrap());
static RE_LEADING_PUNCT: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[\s*,\-/:;]+").unwrap());

static PROCESSOR_PREFIXES: &[&str] = &[
    "INTERAC POS PURCHASE",
    "INTERAC PURCHASE",
    "CONTACTLESS PURCHASE",
    "DEBIT CARD PURCHASE",
    "POS PURCHASE",
    "POS DEBIT",
    "VISA DEBIT",
    "APPLE PAY",
    "GOOGLE PAY",
    "APLPAY",
    "GPAY",
    "PAYPAL *",
    "PAYPAL*",
    "STRIPE*",
    "STRIPE *",
    "CLOVER*",
    "CLOVER *",
    "TST-",
    "TST*",
    "TST *",
    "SQ *",
    "SQ*",
    "PP*",
    "PP *",
    "OPOS",
    "SP ",
    "SP*",
    "SP *",
    "TOAST*",
    "TOAST *",
    "SUMUP *",
    "ZETTLE *",
    "CKO*",
    "WPY*",
    "FSP*",
    "LSP*",
    "LS ",
    "IC*",
    "MONERIS*",
    "PADDLE.NET*",
    "INTUIT *",
    "MB-",
];

static PROTECTED_CANADA_BRANDS: &[&str] = &[
    "AIR CANADA",
    "PETRO-CANADA",
    "PETRO CANADA",
    "BELL CANADA",
    "BANK OF CANADA",
    "SERVICE CANADA",
    "TRANS CANADA",
    "CANADA POST",
];

static MULTI_WORD_CITIES: &[&str] = &[
    "DOWNTOWN TORONTO",
    "DOWNTOWN TORONT",
    "NORTH VANCOUVER",
    "NORTH VANCOUV",
    "WEST VANCOUVER",
    "WEST VANCOUV",
    "NEW WESTMINSTER",
    "NEW WESTMINST",
    "PORT COQUITLAM",
    "PORT COQUITLA",
    "PORT MOODY",
    "WHITE ROCK",
    "MAPLE RIDGE",
    "NORTH YORK",
    "RICHMOND HILL",
    "QUEBEC CITY",
    "RED DEER",
    "ST JOHNS",
    "ST. JOHNS",
    "NEW YORK",
    "SAN FRANCISCO",
    "LOS ANGELES",
];

static SINGLE_WORD_CITIES: &[&str] = &[
    "VANCOUVER",
    "VANC",
    "BURNABY",
    "TORONTO",
    "TORONT",
    "SURREY",
    "DELTA",
    "RICHMOND",
    "COQUITLAM",
    "LANGLEY",
    "ABBOTSFORD",
    "VICTORIA",
    "KELOWNA",
    "NANAIMO",
    "WHISTLER",
    "KAMLOOPS",
    "CHILLIWACK",
    "VERNON",
    "PENTICTON",
    "SCARBOROUGH",
    "ETOBICOKE",
    "MISSISSAUGA",
    "BRAMPTON",
    "MARKHAM",
    "VAUGHAN",
    "OAKVILLE",
    "BURLINGTON",
    "HAMILTON",
    "OTTAWA",
    "WATERLOO",
    "KITCHENER",
    "LONDON",
    "GUELPH",
    "WINDSOR",
    "BARRIE",
    "KINGSTON",
    "CALGARY",
    "EDMONTON",
    "BANFF",
    "JASPER",
    "LETHBRIDGE",
    "MONTREAL",
    "LAVAL",
    "GATINEAU",
    "LONGUEUIL",
    "SHERBROOKE",
    "WINNIPEG",
    "SASKATOON",
    "REGINA",
    "HALIFAX",
    "MONCTON",
    "FREDERICTON",
    "CHARLOTTETOWN",
    "SEATTLE",
    "BELLEVUE",
    "PORTLAND",
    "CHICAGO",
    "AUSTIN",
    "BOSTON",
    "MIAMI",
    "DALLAS",
];

static UNAMBIGUOUS_PROVINCES: &[&str] = &[
    "BC",
    "AB",
    "SK",
    "MB",
    "QC",
    "NB",
    "NS",
    "PE",
    "NL",
    "YT",
    "NT",
    "NU",
    "BRITISH COLUMBIA",
    "ALBERTA",
    "SASKATCHEWAN",
    "MANITOBA",
    "ONTARIO",
    "QUEBEC",
    "NOVA SCOTIA",
    "NEW BRUNSWICK",
];

static ACRONYMS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "BC", "GNC", "H&M", "RBC", "T&T", "LCBO", "TD", "BMO", "CIBC", "HSBC", "ICBC", "CRA",
        "SAQ", "TTC", "KFC", "DQ", "A&W", "JJ", "BCLC", "MEC", "REI", "CVS", "UPS", "DHL", "AT&T",
        "USA", "ATM", "FX", "BBQ", "VIP", "AB", "QC", "NB", "NS", "SK", "MB", "NL", "PE", "YT",
        "NT", "NU",
    ]
    .into_iter()
    .collect()
});

static BRAND_TOKENS: Lazy<HashMap<&'static str, &'static str>> = Lazy::new(|| {
    [
        ("MCDONALD'S", "McDonald's"),
        ("MCDONALDS", "McDonald's"),
        ("DOORDASH", "DoorDash"),
        ("SKIPTHEDISHES", "SkipTheDishes"),
        ("OPENAI", "OpenAI"),
        ("YOUTUBE", "YouTube"),
        ("PAYPAL", "PayPal"),
        ("FEDEX", "FedEx"),
        ("EBAY", "eBay"),
        ("ICLOUD", "iCloud"),
        ("ITUNES", "iTunes"),
        ("FORTISBC", "FortisBC"),
        ("SAVE-ON-FOODS", "Save-On-Foods"),
        ("7-ELEVEN", "7-Eleven"),
        ("PETRO-CANADA", "Petro-Canada"),
        ("WAL-MART", "Walmart"),
        ("WALMART", "Walmart"),
        ("LULULEMON", "Lululemon"),
        ("STARBUCKS", "Starbucks"),
        ("NETFLIX", "Netflix"),
        ("SPOTIFY", "Spotify"),
        ("CHATGPT", "ChatGPT"),
        ("DASHPASS", "DashPass"),
    ]
    .into_iter()
    .collect()
});

/// Words used to split smashed-together uppercase restaurant/merchant names like `KAMURASUSHI`.
static SPLIT_LEXICON: Lazy<Vec<&'static str>> = Lazy::new(|| {
    let mut words = vec![
        "SUSHI",
        "RAMEN",
        "PIZZA",
        "BURGERS",
        "BURGER",
        "GRILL",
        "CAFE",
        "COFFEE",
        "BAKERY",
        "KITCHEN",
        "BISTRO",
        "THAI",
        "PHO",
        "CURRY",
        "SHAWARMA",
        "DONAIR",
        "TACOS",
        "TACO",
        "POKE",
        "NOODLES",
        "NOODLE",
        "DUMPLINGS",
        "DUMPLING",
        "EXPRESS",
        "HOUSE",
        "PALACE",
        "GARDEN",
        "MARKET",
        "MART",
        "FOODS",
        "LIQUOR",
        "STORE",
        "SHOP",
        "DELI",
        "SUBS",
        "WOK",
        "BBQ",
        "KEBAB",
        "FALAFEL",
        "CHICKEN",
        "PASTA",
        "BOBA",
        "DONUTS",
        "BAGELS",
        "BAGEL",
        "BREAD",
        "CAKE",
        "GELATO",
        "CREAMERY",
        "STEAKHOUSE",
        "STEAK",
        "SEAFOOD",
        "WINGS",
        "HOTPOT",
        "IZAKAYA",
        "TERIYAKI",
        "TEMPURA",
        "GYOZA",
        "UDON",
        "SOBA",
        "BENTO",
        "BOWLS",
        "BOWL",
        "SALAD",
        "WRAPS",
        "JUICE",
        "SMOOTHIE",
        "ROASTERY",
        "ROASTERS",
        "BREWERY",
        "TAPROOM",
        "PANTRY",
        "TABLE",
        "DRAGON",
        "GOLDEN",
        "ROYAL",
        "FRESH",
        "TOKYO",
        "OSAKA",
        "KYOTO",
        "SAIGON",
        "BANGKOK",
        "SEOUL",
        "TAIPEI",
        "BEIJING",
        "SZECHUAN",
        "BOMBAY",
        "DELHI",
        "GREEK",
        "ITALIAN",
        "MEXICAN",
        "KOREAN",
        "JAPANESE",
        "VIETNAMESE",
        "CHINESE",
        "HORTONS",
        "DRUGS",
        "SUBWAY",
        "POPEYES",
        "CHIPOTLE",
        "WENDYS",
        "DOMINOS",
        "CANNABIS",
        "DISPENSARY",
        "WINERY",
        "DISTILLERY",
        "NOODE",
        "EATERY",
        "DINER",
    ];
    words.sort_by_key(|a| std::cmp::Reverse(a.len()));
    words
});

static UNSPLIT_WHOLE_WORDS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "STARBUCKS",
        "SHAWARMA",
        "JERUSALEM",
        "MCDONALDS",
        "MCDONALD",
        "CHIPOTLE",
        "POPEYES",
        "SUBWAY",
        "DOMINOS",
        "WALMART",
        "COSTCO",
        "SHOPPERS",
        "LOBLAWS",
        "SAFEWAY",
        "FRESHCO",
        "FORTISBC",
        "TRANSLINK",
        "ROGERS",
        "TELUS",
        "FIDO",
        "NETFLIX",
        "SPOTIFY",
        "OPENAI",
        "YOUTUBE",
        "AMAZON",
        "DOORDASH",
        "SKIPTHEDISHES",
        "INSTACART",
        "RESTAURANT",
        "RESTAURANTS",
        "SUPERMARKET",
        "WHOLESALE",
        "PHARMACY",
        "LIQUOR",
        "CHICKEN",
        "STEAKHOUSE",
        "CREAMERY",
        "PHOENIX",
        "BOWLING",
        "DELICIOUS",
        "THAILAND",
        "PANCAKE",
        "CUPCAKE",
        "CHEESECAKE",
        "HOTDOG",
        "POPCORN",
        "PETSMART",
        "KMART",
        "CANNABIS",
        "DISPENSARY",
        "WINERY",
        "DISTILLERY",
        "EATERY",
    ]
    .into_iter()
    .collect()
});

/// Clean a raw bank/card description (optionally using a statement `merchant_hint`)
/// into a human-friendly display description and canonical merchant name.
pub fn clean_description(raw: &str, merchant_hint: Option<&str>) -> CleanedMerchant {
    let raw_cleaned = clean_single(raw);

    let chosen = if let Some(hint) = merchant_hint {
        let hint_trimmed = hint.trim();
        if hint_trimmed.is_empty() {
            raw_cleaned
        } else {
            let hint_cleaned = clean_single(hint_trimmed);
            if hint_cleaned.is_empty() {
                raw_cleaned
            } else if raw_cleaned.is_empty() {
                hint_cleaned
            } else if raw_cleaned.contains(" / ")
                && !hint_cleaned.contains(" / ")
                && raw_cleaned
                    .to_ascii_lowercase()
                    .starts_with(&hint_cleaned.to_ascii_lowercase())
            {
                // Preserve specific DoorDash/UberEats sub-merchant context when hint is generic.
                raw_cleaned
            } else if is_hint_cleaner(raw, &raw_cleaned, &hint_cleaned) {
                hint_cleaned
            } else {
                raw_cleaned
            }
        }
    } else {
        raw_cleaned
    };

    CleanedMerchant {
        clean_description: chosen.clone(),
        canonical_merchant: chosen,
    }
}

fn is_hint_cleaner(raw: &str, raw_cleaned: &str, hint_cleaned: &str) -> bool {
    if hint_cleaned.eq_ignore_ascii_case(raw_cleaned) {
        return true;
    }
    let lower_hint = hint_cleaned.to_ascii_lowercase();
    const GENERIC_HINTS: &[&str] = &[
        "purchase", "debit", "credit", "payment", "pos", "card", "unknown", "misc", "n/a",
    ];
    if GENERIC_HINTS.contains(&lower_hint.as_str()) {
        return false;
    }

    let hint_mess = messiness_score(hint_cleaned);
    let raw_mess = messiness_score(raw_cleaned);
    if hint_mess < raw_mess {
        return true;
    }
    if hint_mess > raw_mess {
        return false;
    }

    let raw_had_noise = raw.contains('*')
        || raw.contains('#')
        || raw.to_ascii_uppercase().contains(".COM")
        || raw.chars().filter(|c| c.is_ascii_digit()).count() >= 4;

    if !raw_cleaned.contains(' ') && hint_cleaned.contains(' ') {
        return true;
    }

    raw_had_noise || hint_cleaned.len() <= raw_cleaned.len()
}

fn messiness_score(s: &str) -> usize {
    let digits = s.chars().filter(|c| c.is_ascii_digit()).count();
    let weird = s
        .chars()
        .filter(|c| !c.is_alphanumeric() && !" '-&/.".contains(*c))
        .count();
    let url_like =
        if s.to_ascii_lowercase().contains(".com") || s.to_ascii_lowercase().contains("http") {
            3
        } else {
            0
        };
    digits + weird * 2 + url_like
}

fn clean_single(input: &str) -> String {
    let normalized = normalize_ws(&input.replace('’', "'"));
    if normalized.is_empty() {
        return String::new();
    }

    // Preserve already-formatted "DoorDash / <Rest>" idempotently.
    if normalized.to_ascii_lowercase().starts_with("doordash / ") {
        let rest = normalized["doordash / ".len()..].trim();
        let cleaned_rest = clean_single_core(rest, true);
        if cleaned_rest.is_empty() {
            return "DoorDash".to_string();
        }
        return format!("DoorDash / {}", cleaned_rest);
    }

    clean_single_core(&normalized, false)
}

fn clean_single_core(normalized: &str, skip_doordash_prefix: bool) -> String {
    let mut cur = strip_processor_prefixes(normalized);
    if cur.is_empty() {
        return normalized.to_string();
    }

    // Strip URLs before trailing locations / refs.
    let without_url = normalize_ws(&RE_URL.replace_all(&cur, " "));
    if !without_url.is_empty() {
        cur = without_url;
    }

    // Strip reference codes like `*NA0NS7GC1` or `CA*NA0NS7GC1` or `*12345`.
    let without_ref = normalize_ws(&RE_REF_WITH_STAR.replace_all(&cur, " "));
    if !without_ref.is_empty() {
        cur = without_ref;
    }

    // Strip trailing locations, store numbers, and trailing locations revealed after store numbers.
    cur = strip_trailing_locations(&cur);
    cur = strip_store_numbers_and_refs(&cur);
    cur = strip_trailing_locations(&cur);
    cur = strip_store_numbers_and_refs(&cur);
    cur = strip_trailing_corp_suffixes(&cur);

    cur = RE_TRAILING_PUNCT.replace(&cur, "").to_string();
    cur = RE_LEADING_PUNCT.replace(&cur, "").to_string();
    cur = normalize_ws(&cur);

    if cur.is_empty() {
        return title_case_phrase(normalized);
    }

    // Special DoorDash handling (e.g. "DOORDASHKAMURASUSHI", "DD *DOORDASH SUBWAY", "DOORDASH*THAI").
    if !skip_doordash_prefix {
        if let Some(dd) = try_format_doordash(&cur) {
            return dd;
        }
    }

    // Special brand canonicalizations.
    if let Some(brand) = try_canonical_brand(&cur) {
        return brand;
    }

    // Replace remaining asterisks (like "OPENAI *CHATGPT") with spaces.
    let no_stars = normalize_ws(&cur.replace('*', " "));
    let with_splits = split_concatenated_phrase(&no_stars);
    title_case_phrase(&with_splits)
}

fn normalize_ws(s: &str) -> String {
    RE_MULTI_SPACE.replace_all(s.trim(), " ").to_string()
}

fn strip_processor_prefixes(s: &str) -> String {
    let mut cur = s.trim().to_string();
    loop {
        let upper = cur.to_ascii_uppercase();
        let mut matched = false;

        // Special case: "DD *DOORDASH ..." or "DD DOORDASH ..."
        if upper.starts_with("DD *") || upper.starts_with("DD*") || upper.starts_with("DD DOORDASH")
        {
            let offset = if upper.starts_with("DD *") { 4 } else { 3 };
            let rest = cur[offset..].trim_start_matches([' ', '*']);
            if !rest.is_empty() {
                cur = rest.to_string();
                continue;
            }
        }

        for prefix in PROCESSOR_PREFIXES {
            if upper.starts_with(prefix) {
                let rest = &cur[prefix.len()..];
                // Ensure prefixes without trailing separator require boundary (e.g. OPOS, POS PURCHASE)
                let needs_boundary = !prefix.ends_with(['-', '*', ' ']);
                if needs_boundary {
                    if let Some(first_ch) = rest.chars().next() {
                        if first_ch.is_alphanumeric() {
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
                let trimmed = rest.trim_start_matches([' ', '-', '*', ':']);
                if !trimmed.is_empty() {
                    cur = trimmed.to_string();
                    matched = true;
                    break;
                }
            }
        }

        if !matched {
            break;
        }
    }
    cur
}

fn strip_store_numbers_and_refs(s: &str) -> String {
    let mut cur = s.to_string();

    let s1 = normalize_ws(&RE_STORE_NUM.replace_all(&cur, " "));
    if !s1.is_empty() {
        cur = s1;
    }

    let s2 = normalize_ws(&RE_PHONE.replace_all(&cur, ""));
    if !s2.is_empty() {
        cur = s2;
    }

    let s3 = normalize_ws(&RE_TRAILING_DIGITS.replace_all(&cur, ""));
    if !s3.is_empty() {
        cur = s3;
    }

    cur
}

fn strip_trailing_locations(s: &str) -> String {
    let mut cur = normalize_ws(s);

    for _ in 0..4 {
        let before = cur.clone();

        // 1. Postal code at end
        let no_postal = normalize_ws(&RE_POSTAL_CODE.replace(&cur, ""));
        if !no_postal.is_empty() {
            cur = no_postal;
        }

        // 2. Trailing country token
        let upper = cur.to_ascii_uppercase();
        if !PROTECTED_CANADA_BRANDS.iter().any(|b| upper.ends_with(b)) {
            for ctry in ["UNITED STATES", "CANADA", "CAN", "USA", "US", "CA"] {
                // "Toys R Us" style brands end in "R US", which is not a country suffix.
                if ctry == "US" && (upper == "R US" || upper.ends_with(" R US")) {
                    continue;
                }
                if let Some(prefix) = strip_trailing_word(&cur, ctry) {
                    if !prefix.is_empty() {
                        cur = prefix;
                        break;
                    }
                }
            }
        }

        // 3. Trailing province/state
        let upper = cur.to_ascii_uppercase();
        let mut stripped_prov = false;
        for prov in UNAMBIGUOUS_PROVINCES {
            if let Some(prefix) = strip_trailing_word(&cur, prov) {
                if !prefix.is_empty() {
                    cur = prefix;
                    stripped_prov = true;
                    break;
                }
            }
        }
        if !stripped_prov && upper.ends_with(" ON") {
            if let Some(prefix) = strip_trailing_word(&cur, "ON") {
                let raw_ends_upper_on = cur.ends_with(" ON");
                let has_city_before = ends_with_known_city(&prefix);
                let word_count = prefix.split_whitespace().count();
                if !prefix.is_empty() && (has_city_before || (raw_ends_upper_on && word_count >= 2))
                {
                    cur = prefix;
                }
            }
        }

        // 4. Trailing multi-word or single-word city
        for city in MULTI_WORD_CITIES.iter().chain(SINGLE_WORD_CITIES.iter()) {
            if let Some(prefix) = strip_trailing_word(&cur, city) {
                if !prefix.is_empty() {
                    cur = prefix;
                    break;
                }
            }
        }

        cur = RE_TRAILING_PUNCT.replace(&cur, "").trim().to_string();
        if cur == before {
            break;
        }
    }

    cur
}

fn ends_with_known_city(s: &str) -> bool {
    MULTI_WORD_CITIES
        .iter()
        .chain(SINGLE_WORD_CITIES.iter())
        .any(|city| strip_trailing_word(s, city).is_some())
}

fn strip_trailing_word(s: &str, word: &str) -> Option<String> {
    let trimmed = s.trim();
    let upper = trimmed.to_ascii_uppercase();
    if upper == word {
        return None;
    }
    if upper.ends_with(word) {
        let split_at = trimmed.len() - word.len();
        let prev = trimmed[..split_at].chars().last()?;
        if !prev.is_alphanumeric() {
            let prefix = trimmed[..split_at].trim_end_matches([' ', ',', '-']).trim();
            if !prefix.is_empty() {
                return Some(prefix.to_string());
            }
        }
    }
    None
}

fn strip_trailing_corp_suffixes(s: &str) -> String {
    let mut cur = s.trim().to_string();
    for corp in ["INC.", "INC", "LTD.", "LTD", "LLC", "CORP.", "CORP"] {
        if let Some(prefix) = strip_trailing_word(&cur, corp) {
            if !prefix.is_empty() {
                cur = prefix;
                break;
            }
        }
    }
    cur
}

fn try_format_doordash(s: &str) -> Option<String> {
    let upper = s.to_ascii_uppercase();
    if !upper.starts_with("DOORDASH") {
        return None;
    }

    let rest_raw = s["DOORDASH".len()..].trim();
    let rest = rest_raw.trim_start_matches(|c: char| {
        c == '*' || c == '-' || c == '/' || c == ':' || c == '.' || c == ' '
    });

    if rest.is_empty() {
        return Some("DoorDash".to_string());
    }

    let rest_upper = rest.to_ascii_uppercase();
    if matches!(rest_upper.as_str(), "INC" | "CA" | "CANADA" | "COM") {
        return Some("DoorDash".to_string());
    }
    if matches!(rest_upper.as_str(), "PASS" | "DASHPASS") {
        return Some("DoorDash DashPass".to_string());
    }

    let cleaned_rest = clean_single_core(rest, true);
    if cleaned_rest.is_empty() {
        Some("DoorDash".to_string())
    } else {
        Some(format!("DoorDash / {}", cleaned_rest))
    }
}

fn try_canonical_brand(s: &str) -> Option<String> {
    let upper = s.to_ascii_uppercase();
    let compact = upper.replace('*', " ");
    let compact = normalize_ws(&compact);

    let compact = compact.trim_end_matches('.');
    if compact == "AMAZON"
        || compact == "AMZN"
        || compact == "AMZN MKTP"
        || compact == "AMZN MKTP CA"
        || compact == "AMZN MKTP US"
        || compact == "AMAZON.CA"
        || compact == "AMAZON.COM"
        || compact == "AMAZON MKTPLACE"
        || compact.starts_with("AMZN MKTP ")
        || compact.starts_with("AMAZON.CA ")
        || compact.starts_with("AMAZON.COM ")
    {
        return Some("Amazon".to_string());
    }
    if compact.starts_with("AMAZON PRIME") {
        return Some("Amazon Prime".to_string());
    }
    if compact.starts_with("APPLE.COM/BILL")
        || compact.starts_with("ITUNES.COM/BILL")
        || compact == "APPLE.COM"
    {
        return Some("Apple".to_string());
    }
    if compact == "UBER TRIP" || compact.starts_with("UBER TRIP ") {
        return Some("Uber Trip".to_string());
    }
    if compact == "UBER EATS" || compact == "UBEREATS" {
        return Some("Uber Eats".to_string());
    }
    if let Some(stripped) = compact.strip_prefix("UBER EATS ") {
        let rest = stripped.trim();
        if rest.is_empty() || matches!(rest, "CA" | "CANADA" | "PENDING") {
            return Some("Uber Eats".to_string());
        }
        return Some(format!(
            "Uber Eats / {}",
            title_case_phrase(&split_concatenated_phrase(rest))
        ));
    }
    if compact == "MCDONALD'S" || compact == "MCDONALDS" {
        return Some("McDonald's".to_string());
    }
    if compact == "TIM HORTONS" || compact == "TIM HORTON'S" || compact == "TIMHORTONS" {
        return Some("Tim Hortons".to_string());
    }
    if compact == "SAVE-ON-FOODS" || compact == "SAVE ON FOODS" {
        return Some("Save-On-Foods".to_string());
    }
    if compact == "7-ELEVEN" || compact == "7 ELEVEN" {
        return Some("7-Eleven".to_string());
    }
    if compact == "SKIPTHEDISHES" || compact == "SKIP THE DISHES" {
        return Some("SkipTheDishes".to_string());
    }
    if compact == "WAL-MART"
        || compact == "WALMART"
        || compact == "WALMART SUPERCENTRE"
        || compact == "WALMART SUPERCENTER"
        || compact == "WAL-MART SUPERCENTRE"
    {
        return Some("Walmart".to_string());
    }
    if compact == "SHOPPERS DRUG MART" || compact == "SHOPPERSDRUGMART" {
        return Some("Shoppers Drug Mart".to_string());
    }
    if compact == "PETRO-CANADA" || compact == "PETRO CANADA" {
        return Some("Petro-Canada".to_string());
    }
    if compact == "COSTCO WHOLESALE" || compact == "COSTCO" {
        return Some("Costco".to_string());
    }
    if compact == "NETFLIX.COM" || compact == "NETFLIX" {
        return Some("Netflix".to_string());
    }
    if compact == "SPOTIFY" || compact == "SPOTIFY CA" {
        return Some("Spotify".to_string());
    }
    if compact == "STARBUCKS" || compact == "STARBUCKS COFFEE" {
        return Some("Starbucks".to_string());
    }
    None
}

fn split_concatenated_phrase(s: &str) -> String {
    s.split_whitespace()
        .map(split_concatenated_token)
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_concatenated_token(tok: &str) -> String {
    if tok.len() < 6 || !tok.chars().all(|c| c.is_ascii_alphabetic()) {
        return tok.to_string();
    }

    let upper = tok.to_ascii_uppercase();
    if UNSPLIT_WHOLE_WORDS.contains(upper.as_str()) {
        return tok.to_string();
    }

    // First handle CamelCase boundaries if mixed case exists.
    let has_lower = tok.chars().any(|c| c.is_ascii_lowercase());
    let has_upper = tok.chars().any(|c| c.is_ascii_uppercase());
    if has_lower && has_upper {
        let mut out = String::with_capacity(tok.len() + 4);
        for (i, ch) in tok.chars().enumerate() {
            if i > 0 && ch.is_ascii_uppercase() {
                let prev = tok.chars().nth(i - 1).unwrap_or('a');
                if prev.is_ascii_lowercase() {
                    out.push(' ');
                }
            }
            out.push(ch);
        }
        return out;
    }

    // Try dictionary suffix/prefix split on smashed uppercase tokens (e.g. "KAMURASUSHI" -> "KAMURA SUSHI").
    for dict_word in SPLIT_LEXICON.iter() {
        if upper == *dict_word {
            return tok.to_string();
        }
        if upper.ends_with(dict_word) && upper.len() > dict_word.len() + 2 {
            let split_idx = upper.len() - dict_word.len();
            let left = &tok[..split_idx];
            if has_vowel(left) {
                let left_split = split_concatenated_token(left);
                return format!("{} {}", left_split, &tok[split_idx..]);
            }
        }
        if dict_word.len() >= 5 && upper.starts_with(dict_word) && upper.len() > dict_word.len() + 2
        {
            let split_idx = dict_word.len();
            let right = &tok[split_idx..];
            if has_vowel(right) {
                let right_split = split_concatenated_token(right);
                return format!("{} {}", &tok[..split_idx], right_split);
            }
        }
    }

    tok.to_string()
}

fn has_vowel(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c.to_ascii_lowercase(), 'a' | 'e' | 'i' | 'o' | 'u' | 'y'))
}

fn title_case_phrase(s: &str) -> String {
    let words: Vec<&str> = s.split_whitespace().collect();
    let len = words.len();
    words
        .into_iter()
        .enumerate()
        .map(|(i, w)| title_case_word(w, i == 0 || i + 1 == len))
        .collect::<Vec<_>>()
        .join(" ")
}

fn title_case_word(word: &str, is_edge: bool) -> String {
    if word == "&" || word == "/" {
        return word.to_string();
    }

    let upper = word.to_ascii_uppercase();
    if let Some(&brand) = BRAND_TOKENS.get(upper.as_str()) {
        return brand.to_string();
    }
    if ACRONYMS.contains(upper.as_str()) {
        return upper;
    }

    if !is_edge
        && matches!(
            word.to_ascii_lowercase().as_str(),
            "of" | "and" | "the" | "for" | "at" | "by"
        )
    {
        return word.to_ascii_lowercase();
    }

    if word.contains('-') {
        return word
            .split('-')
            .map(|seg| title_case_word(seg, true))
            .collect::<Vec<_>>()
            .join("-");
    }

    if let Some(idx) = word.find('\'') {
        let left = &word[..idx];
        let right = &word[idx + 1..];
        let left_tc = capitalize_simple(left);
        let right_lower = right.to_ascii_lowercase();
        let right_tc = if matches!(
            right_lower.as_str(),
            "s" | "t" | "d" | "m" | "ll" | "re" | "ve"
        ) {
            right_lower
        } else {
            capitalize_simple(right)
        };
        return format!("{}'{}", left_tc, right_tc);
    }

    capitalize_simple(word)
}

fn capitalize_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut cap_next = true;
    for ch in s.chars() {
        if cap_next && ch.is_alphabetic() {
            for uc in ch.to_uppercase() {
                out.push(uc);
            }
            cap_next = false;
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            if !ch.is_alphanumeric() {
                cap_next = false;
            }
        }
    }
    out
}

/// Fuzzy-match a canonical merchant name against existing merchants using
/// `strsim::jaro_winkler` (>= 0.92 threshold on normalized lowercase names and aliases).
pub fn find_fuzzy_merchant_match<'a>(
    canonical: &str,
    existing: &'a [Merchant],
) -> Option<&'a Merchant> {
    let target = normalize_for_fuzzy(canonical);
    if target.is_empty() {
        return None;
    }

    let mut best: Option<(&'a Merchant, f64)> = None;
    let word_count = |s: &str| s.split_whitespace().count();
    let target_words = word_count(&target);
    // Typo tolerance only: names with an extra word ("Costco" vs "Costco Gas") are distinct merchants.
    let typo_sim = |other: &str| {
        if other.is_empty() || word_count(other) != target_words {
            0.0
        } else {
            strsim::jaro_winkler(&target, other)
        }
    };

    for merchant in existing {
        let m_norm = normalize_for_fuzzy(&merchant.canonical_name);
        if m_norm == target {
            return Some(merchant);
        }

        let mut max_sim = typo_sim(&m_norm);

        for alias in &merchant.aliases {
            let a_norm = normalize_for_fuzzy(alias);
            if a_norm == target {
                return Some(merchant);
            }
            max_sim = max_sim.max(typo_sim(&a_norm));
        }

        if max_sim >= 0.92 {
            let replace = match best {
                None => true,
                Some((_, best_sim)) => max_sim > best_sim,
            };
            if replace {
                best = Some((merchant, max_sim));
            }
        }
    }

    best.map(|(m, _)| m)
}

pub(super) fn normalize_for_fuzzy(s: &str) -> String {
    RE_MULTI_SPACE
        .replace_all(&s.trim().to_ascii_lowercase(), " ")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_merchant_cleaning_examples() {
        assert_eq!(
            clean_description("DOORDASHKAMURASUSHI DOWNTOWN TORONT", None).clean_description,
            "DoorDash / Kamura Sushi"
        );
        assert_eq!(
            clean_description("TST-JERUSALEM SHAWARMA", None).clean_description,
            "Jerusalem Shawarma"
        );
        assert_eq!(
            clean_description("AMZN MKTP CA*NA0NS7GC1", None).clean_description,
            "Amazon"
        );
        assert_eq!(
            clean_description("AMAZON.CA*12345", None).clean_description,
            "Amazon"
        );
        assert_eq!(
            clean_description("MCDONALD'S #29166 VANCOUVER", None).clean_description,
            "McDonald's"
        );
        assert_eq!(
            clean_description("MCDONALD'S #26038", None).clean_description,
            "McDonald's"
        );
        assert_eq!(
            clean_description("UBER *TRIP HELP.UBER.COM", None).clean_description,
            "Uber Trip"
        );
        assert_eq!(
            clean_description("BC LIQUOR #123 VANCOUVER", None).clean_description,
            "BC Liquor"
        );
    }

    #[test]
    fn processor_prefixes_and_acronyms_preserved() {
        assert_eq!(
            clean_description("TST*JERUSALEM SHAWARMA BURNABY BC", None).clean_description,
            "Jerusalem Shawarma"
        );
        assert_eq!(
            clean_description("SQ *JJ BEAN COFFEE SURREY BC", None).clean_description,
            "JJ Bean Coffee"
        );
        assert_eq!(
            clean_description("SP BLUE SKY ROASTERY DELTA BC", None).clean_description,
            "Blue Sky Roastery"
        );
        assert_eq!(
            clean_description("PP*STEAM GAMES", None).clean_description,
            "Steam Games"
        );
        assert_eq!(
            clean_description("PAYPAL *SPOTIFY CANADA", None).clean_description,
            "Spotify"
        );
        assert_eq!(
            clean_description("STRIPE*SUBSTACK", None).clean_description,
            "Substack"
        );
        assert_eq!(
            clean_description("CLOVER*CAFE CREPE RICHMOND BC", None).clean_description,
            "Cafe Crepe"
        );
        assert_eq!(
            clean_description("POS PURCHASE GNC STORE 123 CALGARY AB", None).clean_description,
            "GNC"
        );
        assert_eq!(
            clean_description("OPOS H&M #441 MONTREAL QC", None).clean_description,
            "H&M"
        );
        assert_eq!(
            clean_description("INTERAC PURCHASE T&T SUPERMARKET NO. 45 OTTAWA ON", None)
                .clean_description,
            "T&T Supermarket"
        );
        assert_eq!(
            clean_description("LCBO #22 TORONTO ON", None).clean_description,
            "LCBO"
        );
        assert_eq!(
            clean_description("RBC ROYAL BANK", None).clean_description,
            "RBC Royal Bank"
        );
    }

    #[test]
    fn merchant_hint_and_idempotency() {
        let cleaned = clean_description(
            "POS PURCHASE STARBUCKS #9988 VANCOUVER BC",
            Some("STARBUCKS #12"),
        );
        assert_eq!(cleaned.clean_description, "Starbucks");
        assert_eq!(cleaned.canonical_merchant, "Starbucks");

        let dd = clean_description("DOORDASHKAMURASUSHI DOWNTOWN TORONT", None);
        let dd_again = clean_description(&dd.clean_description, None);
        assert_eq!(dd_again.clean_description, "DoorDash / Kamura Sushi");

        // Generic hint must not discard DoorDash restaurant context
        let dd_hint = clean_description("DOORDASHKAMURASUSHI DOWNTOWN TORONT", Some("DOORDASH"));
        assert_eq!(dd_hint.clean_description, "DoorDash / Kamura Sushi");
    }

    #[test]
    fn fuzzy_merchant_matching_threshold() {
        let existing = vec![
            Merchant {
                id: 1,
                canonical_name: "Jerusalem Shawarma".into(),
                aliases: vec!["Jerusalem Shawerma".into()],
                default_category_id: Some(10),
                embedding: None,
            },
            Merchant {
                id: 2,
                canonical_name: "Starbucks".into(),
                aliases: vec![],
                default_category_id: Some(11),
                embedding: None,
            },
        ];

        let matched = find_fuzzy_merchant_match("Jerusalem Shawrma", &existing);
        assert_eq!(matched.map(|m| m.id), Some(1));

        let alias_match = find_fuzzy_merchant_match("jerusalem shawerma", &existing);
        assert_eq!(alias_match.map(|m| m.id), Some(1));

        let unrelated = find_fuzzy_merchant_match("Best Buy", &existing);
        assert!(unrelated.is_none());
    }

    #[test]
    fn extended_processor_prefixes_and_phone_numbers_strip_cleanly() {
        assert_eq!(
            clean_description("LS PACIFIC ROASTERS VANCOUVER BC", None).clean_description,
            "Pacific Roasters"
        );
        assert_eq!(
            clean_description("LSP*BISTRO MARAIS TORONTO ON", None).clean_description,
            "Bistro Marais"
        );
        assert_eq!(
            clean_description("IC* INSTACART GROCERY", None).clean_description,
            "Instacart Grocery"
        );
        assert_eq!(
            clean_description("MONERIS*CAFE SOLEIL MONTREAL QC", None).clean_description,
            "Cafe Soleil"
        );
        assert_eq!(
            clean_description("PADDLE.NET*OBSIDIAN", None).clean_description,
            "Obsidian"
        );
        assert_eq!(
            clean_description("INTUIT *QUICKBOOKS CANADA", None).clean_description,
            "Quickbooks"
        );
        assert_eq!(
            clean_description("MB-BC HYDRO PAYMENT", None).clean_description,
            "BC Hydro Payment"
        );
        assert_eq!(
            clean_description("NETFLIX.COM 1-866-579-7172", None).clean_description,
            "Netflix"
        );
        assert_eq!(
            clean_description("ACME COFFEE 8005551234", None).clean_description,
            "Acme Coffee"
        );
    }

    #[test]
    fn trailing_us_and_embedded_lexicon_words_do_not_mangle_known_brands() {
        assert_eq!(
            clean_description("TOYS R US #3541 BURNABY BC", None).clean_description,
            "Toys R Us"
        );
        assert_eq!(
            clean_description("BABIES R US", None).clean_description,
            "Babies R Us"
        );
        assert_eq!(
            clean_description("PETSMART #1234 VANCOUVER BC", None).clean_description,
            "Petsmart"
        );
    }

    #[test]
    fn fuzzy_merchant_matching_keeps_word_extended_names_distinct() {
        let existing = vec![
            Merchant {
                id: 1,
                canonical_name: "Costco".into(),
                aliases: vec![],
                default_category_id: Some(10),
                embedding: None,
            },
            Merchant {
                id: 2,
                canonical_name: "Canadian Tire".into(),
                aliases: vec![],
                default_category_id: Some(11),
                embedding: None,
            },
        ];

        assert!(find_fuzzy_merchant_match("Costco Gas", &existing).is_none());
        assert!(find_fuzzy_merchant_match("Canadian Tire Gas", &existing).is_none());
        assert_eq!(
            find_fuzzy_merchant_match("Canadian Tyre", &existing).map(|m| m.id),
            Some(2)
        );

        let extended = vec![Merchant {
            id: 3,
            canonical_name: "Costco Gas".into(),
            aliases: vec![],
            default_category_id: Some(12),
            embedding: None,
        }];
        assert!(find_fuzzy_merchant_match("Costco", &extended).is_none());
    }
}

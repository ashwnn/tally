use crate::error::{FinanceError, Result};
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A single extracted text fragment with its PDF page coordinates (origin at bottom-left, y upward).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PositionedSpan {
    pub page: usize,
    pub x: f32,
    pub y: f32,
    pub text: String,
}

/// A horizontal row of spans grouped by y-coordinate and ordered left-to-right.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfRow {
    pub page: usize,
    pub line_num: usize,
    pub y: f32,
    pub spans: Vec<PositionedSpan>,
}

impl PdfRow {
    /// Concatenate all span texts on this row with single spaces.
    pub fn text(&self) -> String {
        self.spans
            .iter()
            .map(|s| s.text.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Extracted positioned text spans across all pages of a PDF document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfDocumentData {
    pub page_count: usize,
    pub pages: Vec<Vec<PositionedSpan>>,
}

pub(crate) fn has_pdf_header(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(1024)]
        .windows(5)
        .any(|w| w == b"%PDF-")
}

pub(crate) fn extract_statement_pdf(input: &super::ParserInput) -> Result<PdfDocumentData> {
    extract_pdf_spans(&input.bytes, input.max_statement_bytes, input.max_pdf_pages)
}

/// Validate PDF byte bounds and `%PDF-` header before invoking any parser backend.
pub fn validate_pdf_bytes(bytes: &[u8], max_bytes: u64) -> Result<()> {
    if bytes.is_empty() {
        return Err(FinanceError::Parse(
            "File is empty (0 bytes); expected a valid PDF statement.".into(),
        ));
    }
    if (bytes.len() as u64) > max_bytes {
        return Err(FinanceError::Parse(format!(
            "PDF file size ({} bytes) exceeds configured limit ({} bytes).",
            bytes.len(),
            max_bytes
        )));
    }
    if !has_pdf_header(bytes) {
        if bytes.starts_with(b"{")
            && bytes[..bytes.len().min(1024)]
                .windows(8)
                .any(|w| w == b"DOCS-000")
        {
            return Err(FinanceError::Parse(
                "The bank returned a download error (DOCS-000). Download the statement again."
                    .into(),
            ));
        }
        return Err(FinanceError::Parse(format!(
            "Not a valid PDF file ({} bytes, missing %PDF- header). Re-download the statement.",
            bytes.len()
        )));
    }
    Ok(())
}

/// Extract positioned text spans from a PDF byte buffer.
///
/// Enforces `max_bytes` and `max_pages` and validates the `%PDF-` header.
/// Attempts dynamic `pdfium-render` first for maximal layout accuracy, falling back
/// cleanly to the pure-Rust `lopdf` content-stream extractor when no `pdfium` shared
/// library is installed on the host.
pub fn extract_pdf_spans(
    bytes: &[u8],
    max_bytes: u64,
    max_pages: usize,
) -> Result<PdfDocumentData> {
    validate_pdf_bytes(bytes, max_bytes)?;

    if let Some(pdfium) = try_bind_pdfium() {
        if let Ok(doc) = extract_pdf_spans_pdfium(&pdfium, bytes, max_pages) {
            return Ok(doc);
        }
    }

    extract_pdf_spans_lopdf(bytes, max_bytes, max_pages)
}

fn try_bind_pdfium() -> Option<Pdfium> {
    let exe_path = std::env::current_exe().ok()?;
    let dir = exe_path.parent()?;
    let library_path = Pdfium::pdfium_platform_library_name_at_path(dir);
    let bindings = Pdfium::bind_to_library(library_path).ok()?;
    Some(Pdfium::new(bindings))
}

#[allow(deprecated)]
fn extract_pdf_spans_pdfium(
    pdfium: &Pdfium,
    bytes: &[u8],
    max_pages: usize,
) -> Result<PdfDocumentData> {
    let document = pdfium
        .load_pdf_from_byte_slice(bytes, Some(""))
        .map_err(|e| FinanceError::Parse(format!("Failed to open PDF with Pdfium: {:?}", e)))?;

    let page_count = document.pages().len() as usize;
    if page_count == 0 {
        return Err(FinanceError::Parse("PDF contains zero pages.".into()));
    }
    if page_count > max_pages {
        return Err(FinanceError::Parse(format!(
            "PDF has {} pages, exceeding configured limit of {} pages.",
            page_count, max_pages
        )));
    }

    let mut pages = Vec::with_capacity(page_count);
    for (idx, page) in document.pages().iter().enumerate() {
        let page_num = idx + 1;
        let page_text = page.text().map_err(|e| {
            FinanceError::Parse(format!(
                "Failed to extract text from PDF page {}: {:?}",
                page_num, e
            ))
        })?;

        let mut spans = Vec::new();
        let mut buf = String::new();
        let mut span_x: f32 = 0.0;
        let mut span_y: f32 = 0.0;
        let mut prev_right: f32 = 0.0;
        let mut prev_y: f32 = 0.0;
        let mut has_active = false;

        for ch in page_text.chars().iter() {
            let Some(u) = ch.unicode_string() else {
                continue;
            };
            if u == "\r" || u == "\n" {
                flush_span(
                    &mut spans,
                    page_num,
                    span_x,
                    span_y,
                    &mut buf,
                    &mut has_active,
                );
                continue;
            }
            let Ok(bounds) = ch.loose_bounds() else {
                continue;
            };
            let left = bounds.left.value;
            let right = bounds.right.value;
            let bottom = bounds.bottom.value;

            if u == " " || u == "\t" {
                if has_active && !buf.ends_with(' ') {
                    buf.push(' ');
                }
                continue;
            }

            if !has_active {
                span_x = left;
                span_y = bottom;
                prev_y = bottom;
                prev_right = right.max(left + 2.0);
                buf.push_str(&u);
                has_active = true;
            } else {
                let y_changed = (bottom - prev_y).abs() > 2.5;
                let gap = left - prev_right;
                let large_jump = gap > 6.0 || gap < -4.0;
                if y_changed || large_jump {
                    flush_span(
                        &mut spans,
                        page_num,
                        span_x,
                        span_y,
                        &mut buf,
                        &mut has_active,
                    );
                    span_x = left;
                    span_y = bottom;
                    buf.push_str(&u);
                    has_active = true;
                } else {
                    buf.push_str(&u);
                }
                prev_y = bottom;
                prev_right = right.max(left + 2.0);
            }
        }
        flush_span(
            &mut spans,
            page_num,
            span_x,
            span_y,
            &mut buf,
            &mut has_active,
        );
        pages.push(spans);
    }

    Ok(PdfDocumentData { page_count, pages })
}

fn flush_span(
    spans: &mut Vec<PositionedSpan>,
    page: usize,
    x: f32,
    y: f32,
    buf: &mut String,
    has_active: &mut bool,
) {
    let trimmed = buf.trim();
    if !trimmed.is_empty() {
        spans.push(PositionedSpan {
            page,
            x,
            y,
            text: trimmed.to_string(),
        });
    }
    buf.clear();
    *has_active = false;
}

/// Pure-Rust `lopdf` content-stream text + coordinate extractor.
///
/// Tracks the graphics state CTM (`q`/`Q`/`cm`) and text matrices (`BT`/`ET`/`Tm`/`Td`/`TD`/`T*`/`TL`/`Tj`/`TJ`/`'`/`"`)
/// as well as Form XObjects (`Do`) to yield accurate `(x, y)` coordinates in PDF user units.
pub fn extract_pdf_spans_lopdf(
    bytes: &[u8],
    max_bytes: u64,
    max_pages: usize,
) -> Result<PdfDocumentData> {
    validate_pdf_bytes(bytes, max_bytes)?;

    let mut doc = Document::load_mem(bytes)
        .map_err(|e| FinanceError::Parse(format!("Failed to parse PDF document: {}", e)))?;

    if doc.is_encrypted() && doc.decrypt("").is_err() {
        return Err(FinanceError::Parse(
            "PDF is password-protected or encrypted and cannot be read without a password.".into(),
        ));
    }

    let pages_map = doc.get_pages();
    let page_count = pages_map.len();
    if page_count == 0 {
        return Err(FinanceError::Parse("PDF contains zero pages.".into()));
    }
    if page_count > max_pages {
        return Err(FinanceError::Parse(format!(
            "PDF has {} pages, exceeding configured limit of {} pages.",
            page_count, max_pages
        )));
    }

    let mut pages = Vec::with_capacity(page_count);
    for (idx, (&_page_no, &page_id)) in pages_map.iter().enumerate() {
        let page_num = idx + 1;
        let max_stream_bytes = max_bytes.min(usize::MAX as u64) as usize;
        let content_bytes = doc
            .get_page_content_with_limit(page_id, max_stream_bytes)
            .map_err(|err| {
                FinanceError::Parse(format!(
                    "Failed to read content on PDF page {page_num}: {err}"
                ))
            })?;

        let page_fonts = doc.get_page_fonts(page_id).unwrap_or_default();
        let page_xobjects = collect_page_xobjects(&doc, page_id);
        let mut spans = Vec::new();
        let mut state = GraphicsState::default();
        let mut stack = Vec::new();

        interpret_content_stream(
            &doc,
            &content_bytes,
            &page_fonts,
            &page_xobjects,
            page_num,
            &mut state,
            &mut stack,
            &mut spans,
            &mut FormBudget {
                invocations: 4096,
                bytes: max_stream_bytes,
            },
            0,
        )?;
        pages.push(spans);
    }

    Ok(PdfDocumentData { page_count, pages })
}

struct FormBudget {
    invocations: usize,
    bytes: usize,
}

const IDENTITY_MATRIX: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

#[derive(Debug, Clone)]
struct GraphicsState {
    ctm: [f32; 6],
    font_name: Option<Vec<u8>>,
    font_size: f32,
    tl: f32,
    tc: f32,
    tw: f32,
    th: f32,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: IDENTITY_MATRIX,
            font_name: None,
            font_size: 10.0,
            tl: 0.0,
            tc: 0.0,
            tw: 0.0,
            th: 1.0,
        }
    }
}

fn mul_matrix(m1: &[f32; 6], m2: &[f32; 6]) -> [f32; 6] {
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

fn obj_to_f32(obj: &Object) -> Option<f32> {
    obj.as_float().ok()
}

fn collect_page_xobjects(doc: &Document, dict_id: ObjectId) -> BTreeMap<Vec<u8>, ObjectId> {
    let mut out = BTreeMap::new();
    let Ok(page_obj) = doc.get_object(dict_id) else {
        return out;
    };
    let Ok(dict) = page_obj.as_dict() else {
        return out;
    };
    collect_xobjects_from_dict(doc, dict, &mut out);
    out
}

fn collect_xobjects_from_dict(
    doc: &Document,
    dict: &Dictionary,
    out: &mut BTreeMap<Vec<u8>, ObjectId>,
) {
    let Ok(res_obj) = dict.get(b"Resources") else {
        return;
    };
    let Ok((_, res_resolved)) = doc.dereference(res_obj) else {
        return;
    };
    let Ok(res_dict) = res_resolved.as_dict() else {
        return;
    };
    let Ok(xobj_entry) = res_dict.get(b"XObject") else {
        return;
    };
    let Ok((_, xobj_resolved)) = doc.dereference(xobj_entry) else {
        return;
    };
    let Ok(xobj_dict) = xobj_resolved.as_dict() else {
        return;
    };
    for (name, val) in xobj_dict.iter() {
        if let Ok(id) = val.as_reference() {
            out.insert(name.clone(), id);
        }
    }
}

fn collect_fonts_from_dict<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
) -> BTreeMap<Vec<u8>, &'a Dictionary> {
    let mut out = BTreeMap::new();
    let Ok(res_obj) = dict.get(b"Resources") else {
        return out;
    };
    let Ok((_, res_resolved)) = doc.dereference(res_obj) else {
        return out;
    };
    let Ok(res_dict) = res_resolved.as_dict() else {
        return out;
    };
    let Ok(fonts_entry) = res_dict.get(b"Font") else {
        return out;
    };
    let Ok((_, fonts_resolved)) = doc.dereference(fonts_entry) else {
        return out;
    };
    let Ok(fonts_dict) = fonts_resolved.as_dict() else {
        return out;
    };
    for (name, val) in fonts_dict.iter() {
        if let Ok((_, resolved)) = doc.dereference(val) {
            if let Ok(fdict) = resolved.as_dict() {
                out.insert(name.clone(), fdict);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn interpret_content_stream(
    doc: &Document,
    content_bytes: &[u8],
    page_fonts: &BTreeMap<Vec<u8>, &Dictionary>,
    page_xobjects: &BTreeMap<Vec<u8>, ObjectId>,
    page_num: usize,
    state: &mut GraphicsState,
    stack: &mut Vec<GraphicsState>,
    spans: &mut Vec<PositionedSpan>,
    budget: &mut FormBudget,
    depth: usize,
) -> Result<()> {
    if depth > 8 {
        return Ok(());
    }

    let content = Content::decode(content_bytes).map_err(|e| {
        FinanceError::Parse(format!(
            "Failed to decode PDF content stream on page {}: {}",
            page_num, e
        ))
    })?;

    let mut encodings = BTreeMap::new();
    for (name, dict) in page_fonts {
        if let Ok(enc) = dict.get_font_encoding(doc) {
            encodings.insert(name.clone(), enc);
        }
    }

    let mut tm = IDENTITY_MATRIX;
    let mut tlm = IDENTITY_MATRIX;

    let decode_str = |font_name: Option<&[u8]>, raw_bytes: &[u8]| -> String {
        if let Some(enc) = font_name.and_then(|n| encodings.get(n)) {
            if let Ok(decoded) = Document::decode_text(enc, raw_bytes) {
                if !decoded.is_empty() {
                    return decoded;
                }
            }
        }
        fallback_decode_pdf_bytes(raw_bytes)
    };

    for op in &content.operations {
        match op.operator.as_str() {
            "q" => {
                if stack.len() < 64 {
                    stack.push(state.clone());
                }
            }
            "Q" => {
                if let Some(prev) = stack.pop() {
                    *state = prev;
                }
            }
            "cm" => {
                if op.operands.len() >= 6 {
                    if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                        obj_to_f32(&op.operands[0]),
                        obj_to_f32(&op.operands[1]),
                        obj_to_f32(&op.operands[2]),
                        obj_to_f32(&op.operands[3]),
                        obj_to_f32(&op.operands[4]),
                        obj_to_f32(&op.operands[5]),
                    ) {
                        state.ctm = mul_matrix(&[a, b, c, d, e, f], &state.ctm);
                    }
                }
            }
            "BT" => {
                tm = IDENTITY_MATRIX;
                tlm = IDENTITY_MATRIX;
            }
            "ET" => {}
            "Tf" => {
                if op.operands.len() >= 2 {
                    if let Ok(name) = op.operands[0].as_name() {
                        state.font_name = Some(name.to_vec());
                    }
                    if let Some(sz) = obj_to_f32(&op.operands[1]) {
                        if sz.abs() > 0.01 {
                            state.font_size = sz;
                        }
                    }
                }
            }
            "Tc" => {
                if let Some(v) = op.operands.first().and_then(obj_to_f32) {
                    state.tc = v;
                }
            }
            "Tw" => {
                if let Some(v) = op.operands.first().and_then(obj_to_f32) {
                    state.tw = v;
                }
            }
            "Tz" => {
                if let Some(v) = op.operands.first().and_then(obj_to_f32) {
                    state.th = v / 100.0;
                }
            }
            "TL" => {
                if let Some(v) = op.operands.first().and_then(obj_to_f32) {
                    state.tl = v;
                }
            }
            "Tm" => {
                if op.operands.len() >= 6 {
                    if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                        obj_to_f32(&op.operands[0]),
                        obj_to_f32(&op.operands[1]),
                        obj_to_f32(&op.operands[2]),
                        obj_to_f32(&op.operands[3]),
                        obj_to_f32(&op.operands[4]),
                        obj_to_f32(&op.operands[5]),
                    ) {
                        tm = [a, b, c, d, e, f];
                        tlm = tm;
                    }
                }
            }
            "Td" => {
                if op.operands.len() >= 2 {
                    let tx = obj_to_f32(&op.operands[0]).unwrap_or(0.0);
                    let ty = obj_to_f32(&op.operands[1]).unwrap_or(0.0);
                    tlm = mul_matrix(&[1.0, 0.0, 0.0, 1.0, tx, ty], &tlm);
                    tm = tlm;
                }
            }
            "TD" => {
                if op.operands.len() >= 2 {
                    let tx = obj_to_f32(&op.operands[0]).unwrap_or(0.0);
                    let ty = obj_to_f32(&op.operands[1]).unwrap_or(0.0);
                    state.tl = -ty;
                    tlm = mul_matrix(&[1.0, 0.0, 0.0, 1.0, tx, ty], &tlm);
                    tm = tlm;
                }
            }
            "T*" => {
                tlm = mul_matrix(&[1.0, 0.0, 0.0, 1.0, 0.0, -state.tl], &tlm);
                tm = tlm;
            }
            "Tj" => {
                if let Some(Object::String(raw_bytes, _)) = op.operands.first() {
                    let decoded = decode_str(state.font_name.as_deref(), raw_bytes);
                    emit_decoded_string(page_num, state, &mut tm, &decoded, spans);
                }
            }
            "'" => {
                tlm = mul_matrix(&[1.0, 0.0, 0.0, 1.0, 0.0, -state.tl], &tlm);
                tm = tlm;
                if let Some(Object::String(raw_bytes, _)) = op.operands.first() {
                    let decoded = decode_str(state.font_name.as_deref(), raw_bytes);
                    emit_decoded_string(page_num, state, &mut tm, &decoded, spans);
                }
            }
            "\"" => {
                if op.operands.len() >= 3 {
                    if let Some(aw) = obj_to_f32(&op.operands[0]) {
                        state.tw = aw;
                    }
                    if let Some(ac) = obj_to_f32(&op.operands[1]) {
                        state.tc = ac;
                    }
                    tlm = mul_matrix(&[1.0, 0.0, 0.0, 1.0, 0.0, -state.tl], &tlm);
                    tm = tlm;
                    if let Object::String(raw_bytes, _) = &op.operands[2] {
                        let decoded = decode_str(state.font_name.as_deref(), raw_bytes);
                        emit_decoded_string(page_num, state, &mut tm, &decoded, spans);
                    }
                }
            }
            "TJ" => {
                if let Some(Object::Array(items)) = op.operands.first() {
                    emit_tj_array(page_num, state, &mut tm, items, &decode_str, spans);
                }
            }
            "Do" => {
                if let Some(name) = op.operands.first().and_then(|o| o.as_name().ok()) {
                    if let Some(&xobj_id) = page_xobjects.get(name) {
                        if let Ok(Object::Stream(stream)) = doc.get_object(xobj_id) {
                            let is_form = stream
                                .dict
                                .get(b"Subtype")
                                .ok()
                                .and_then(|o| o.as_name().ok())
                                .map(|n| n == b"Form")
                                .unwrap_or(false);
                            if is_form && budget.invocations > 0 {
                                budget.invocations -= 1;
                                let saved_state = state.clone();
                                let saved_stack_len = stack.len();
                                if let Ok(mat_obj) = stream.dict.get(b"Matrix") {
                                    if let Ok(arr) = mat_obj.as_array() {
                                        if arr.len() >= 6 {
                                            if let (
                                                Some(a),
                                                Some(b),
                                                Some(c),
                                                Some(d),
                                                Some(e),
                                                Some(f),
                                            ) = (
                                                obj_to_f32(&arr[0]),
                                                obj_to_f32(&arr[1]),
                                                obj_to_f32(&arr[2]),
                                                obj_to_f32(&arr[3]),
                                                obj_to_f32(&arr[4]),
                                                obj_to_f32(&arr[5]),
                                            ) {
                                                state.ctm =
                                                    mul_matrix(&[a, b, c, d, e, f], &state.ctm);
                                            }
                                        }
                                    }
                                }
                                let form_fonts = {
                                    let mut f = page_fonts.clone();
                                    for (k, v) in collect_fonts_from_dict(doc, &stream.dict) {
                                        f.insert(k, v);
                                    }
                                    f
                                };
                                let mut form_xobjects = page_xobjects.clone();
                                collect_xobjects_from_dict(doc, &stream.dict, &mut form_xobjects);
                                let form_bytes = if stream.dict.has(b"Filter") {
                                    stream.decompressed_content_with_limit(budget.bytes).ok()
                                } else {
                                    (stream.content.len() <= budget.bytes)
                                        .then(|| stream.content.clone())
                                };
                                if let Some(form_bytes) = &form_bytes {
                                    budget.bytes = budget.bytes.saturating_sub(form_bytes.len());
                                }
                                let _ = form_bytes.map(|form_bytes| {
                                    interpret_content_stream(
                                        doc,
                                        &form_bytes,
                                        &form_fonts,
                                        &form_xobjects,
                                        page_num,
                                        state,
                                        stack,
                                        spans,
                                        budget,
                                        depth + 1,
                                    )
                                });
                                stack.truncate(saved_stack_len);
                                *state = saved_state;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Ok(())
}

fn estimate_text_advance(state: &GraphicsState, text: &str) -> f32 {
    let char_count = text.chars().count() as f32;
    let space_count = text.chars().filter(|&c| c == ' ').count() as f32;
    let base_w = 0.52 * state.font_size.abs() * state.th * char_count;
    let tracking = state.tc * char_count + state.tw * space_count;
    base_w + tracking
}

fn emit_decoded_string(
    page_num: usize,
    state: &GraphicsState,
    tm: &mut [f32; 6],
    decoded: &str,
    spans: &mut Vec<PositionedSpan>,
) {
    let combined = mul_matrix(tm, &state.ctm);
    let x = combined[4];
    let y = combined[5];
    let trimmed = decoded.trim();
    if !trimmed.is_empty() {
        spans.push(PositionedSpan {
            page: page_num,
            x,
            y,
            text: trimmed.to_string(),
        });
    }
    let advance = estimate_text_advance(state, decoded);
    *tm = mul_matrix(&[1.0, 0.0, 0.0, 1.0, advance, 0.0], tm);
}

fn emit_tj_array<F>(
    page_num: usize,
    state: &GraphicsState,
    tm: &mut [f32; 6],
    items: &[Object],
    decode_str: &F,
    spans: &mut Vec<PositionedSpan>,
) where
    F: Fn(Option<&[u8]>, &[u8]) -> String,
{
    let mut buf = String::new();
    let mut active = false;
    let mut span_x = 0.0f32;
    let mut span_y = 0.0f32;

    for item in items {
        match item {
            Object::String(raw_bytes, _) => {
                let decoded = decode_str(state.font_name.as_deref(), raw_bytes);
                if !active {
                    let combined = mul_matrix(tm, &state.ctm);
                    span_x = combined[4];
                    span_y = combined[5];
                    active = true;
                }
                buf.push_str(&decoded);
                let advance = estimate_text_advance(state, &decoded);
                *tm = mul_matrix(&[1.0, 0.0, 0.0, 1.0, advance, 0.0], tm);
            }
            Object::Integer(_) | Object::Real(_) => {
                let n = obj_to_f32(item).unwrap_or(0.0);
                let dx_text = -(n / 1000.0) * state.font_size.abs() * state.th;
                let combined = mul_matrix(tm, &state.ctm);
                let scale_x = (combined[0] * combined[0] + combined[1] * combined[1]).sqrt();
                let dx_user = dx_text * if scale_x > 0.01 { scale_x } else { 1.0 };

                if dx_user.abs() > 6.0 {
                    flush_span(spans, page_num, span_x, span_y, &mut buf, &mut active);
                } else if dx_user >= 0.15 * state.font_size.abs() * scale_x
                    && active
                    && !buf.ends_with(' ')
                {
                    buf.push(' ');
                }
                *tm = mul_matrix(&[1.0, 0.0, 0.0, 1.0, dx_text, 0.0], tm);
            }
            _ => {}
        }
    }

    flush_span(spans, page_num, span_x, span_y, &mut buf, &mut active);
}

fn fallback_decode_pdf_bytes(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }
    bytes
        .iter()
        .map(|&b| match b {
            0x80 => '\u{20AC}',
            0x91 => '\u{2018}',
            0x92 => '\u{2019}',
            0x93 => '\u{201C}',
            0x94 => '\u{201D}',
            0x95 => '\u{2022}',
            0x96 => '\u{2013}',
            0x97 => '\u{2014}',
            _ => b as char,
        })
        .collect()
}

/// Group spans on `page` into horizontal rows sorted top-to-bottom (descending `y`),
/// with spans inside each row sorted left-to-right (ascending `x`).
///
/// Optional `x_min` and `x_max` bounds crop out left-margin printer codes or right-hand panels.
pub fn group_spans_into_rows(
    spans: &[PositionedSpan],
    page: usize,
    y_tolerance: f32,
    x_min: Option<f32>,
    x_max: Option<f32>,
) -> Vec<PdfRow> {
    let mut filtered: Vec<PositionedSpan> = spans
        .iter()
        .filter(|s| s.page == page)
        .filter(|s| !s.text.trim().is_empty())
        .filter(|s| s.x.is_finite() && s.y.is_finite())
        .filter(|s| x_min.is_none_or(|min_x| s.x >= min_x))
        .filter(|s| x_max.is_none_or(|max_x| s.x <= max_x))
        .cloned()
        .collect();

    if filtered.is_empty() {
        return Vec::new();
    }

    // Sort top-to-bottom (descending y), then left-to-right (ascending x)
    filtered.sort_by(|a, b| {
        b.y.partial_cmp(&a.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });

    let tol = y_tolerance.max(0.1);
    let mut rows: Vec<PdfRow> = Vec::new();
    let mut current_spans: Vec<PositionedSpan> = Vec::new();
    let mut anchor_y = filtered[0].y;

    for span in filtered {
        if (span.y - anchor_y).abs() <= tol {
            current_spans.push(span);
        } else {
            finalize_row(&mut rows, page, &mut current_spans);
            anchor_y = span.y;
            current_spans.push(span);
        }
    }
    finalize_row(&mut rows, page, &mut current_spans);

    // Ensure rows are sorted descending by y, and number lines 1..=N
    rows.sort_by(|a, b| b.y.partial_cmp(&a.y).unwrap_or(std::cmp::Ordering::Equal));
    for (idx, row) in rows.iter_mut().enumerate() {
        row.line_num = idx + 1;
    }
    rows
}

fn finalize_row(rows: &mut Vec<PdfRow>, page: usize, spans: &mut Vec<PositionedSpan>) {
    if spans.is_empty() {
        return;
    }
    spans.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
    let avg_y = spans.iter().map(|s| s.y).sum::<f32>() / (spans.len() as f32);
    rows.push(PdfRow {
        page,
        line_num: 0,
        y: avg_y,
        spans: std::mem::take(spans),
    });
}

/// Render extracted PDF pages into reading-order plain text for fast statement format detection.
pub fn extract_plain_text(doc: &PdfDocumentData) -> String {
    let mut pages_text = Vec::with_capacity(doc.page_count);
    for (idx, page_spans) in doc.pages.iter().enumerate() {
        let rows = group_spans_into_rows(page_spans, idx + 1, 3.0, None, None);
        let page_lines: Vec<String> = rows.into_iter().map(|r| r.text()).collect();
        pages_text.push(page_lines.join("\n"));
    }
    pages_text.join("\n\n")
}

#[cfg(test)]
pub(crate) mod test_pdf_builder {
    use lopdf::content::{Content, Operation};
    use lopdf::{dictionary, Document, Object, Stream};

    /// Build an in-memory multi-page PDF with positioned text entries `(x, y, text)` per page.
    pub fn build_test_pdf(pages_ops: Vec<Vec<(f32, f32, &str)>>) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! {
                "F1" => font_id,
            },
        });

        let mut page_ids = Vec::with_capacity(pages_ops.len());
        for items in pages_ops {
            let mut ops = Vec::new();
            for (x, y, text) in items {
                ops.push(Operation::new("BT", vec![]));
                ops.push(Operation::new(
                    "Tf",
                    vec![Object::Name(b"F1".to_vec()), Object::Integer(10)],
                ));
                ops.push(Operation::new(
                    "Tm",
                    vec![
                        Object::Integer(1),
                        Object::Integer(0),
                        Object::Integer(0),
                        Object::Integer(1),
                        Object::Real(x as f64),
                        Object::Real(y as f64),
                    ],
                ));
                ops.push(Operation::new("Tj", vec![Object::string_literal(text)]));
                ops.push(Operation::new("ET", vec![]));
            }
            let content = Content { operations: ops };
            let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => Object::Reference(pages_id),
                "MediaBox" => vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(612),
                    Object::Integer(792),
                ],
                "Resources" => Object::Reference(resources_id),
                "Contents" => Object::Reference(content_id),
            });
            page_ids.push(page_id);
        }

        let kids: Vec<Object> = page_ids.iter().map(|&id| Object::Reference(id)).collect();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => Object::Array(kids),
                "Count" => Object::Integer(page_ids.len() as i64),
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => Object::Reference(pages_id),
        });
        doc.trailer.set("Root", Object::Reference(catalog_id));
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;
    use test_pdf_builder::build_test_pdf;

    #[test]
    fn rejects_non_pdf_server_error_file_with_clear_message() {
        let error_payload = b"Sorry, an unexpected error occurred on our servers. 500.";
        assert_eq!(error_payload.len(), 56);
        let err = extract_pdf_spans(error_payload, 25 * 1024 * 1024, 100).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("missing %PDF- header"),
            "unexpected err: {}",
            msg
        );
        assert!(msg.contains("56 bytes"), "unexpected err: {}", msg);
    }

    #[test]
    fn enforces_max_pdf_bytes_and_max_pdf_pages() {
        let pdf_bytes = build_test_pdf(vec![
            vec![(50.0, 700.0, "Page 1")],
            vec![(50.0, 700.0, "Page 2")],
            vec![(50.0, 700.0, "Page 3")],
        ]);
        assert!(extract_pdf_spans(&pdf_bytes, 100, 100).is_err());
        assert!(extract_pdf_spans(&pdf_bytes, 1024 * 1024, 2).is_err());
        let ok = extract_pdf_spans_lopdf(&pdf_bytes, 1024 * 1024, 3).unwrap();
        assert_eq!(ok.page_count, 3);
    }

    #[test]
    fn groups_rows_top_to_bottom_and_crops_x_bounds() {
        let pdf_bytes = build_test_pdf(vec![vec![
            (18.0, 650.0, "PRINTER_CODE_999"),
            (50.0, 700.0, "Date"),
            (120.0, 700.0, "Description"),
            (360.0, 700.0, "Amount"),
            (460.0, 700.0, "RIGHT_PANEL"),
            (50.0, 650.0, "15 Sep"),
            (120.0, 650.2, "TIM HORTONS"),
            (360.0, 649.8, "4.50"),
            (460.0, 650.0, "IGNORED_REWARDS"),
        ]]);

        let doc = extract_pdf_spans_lopdf(&pdf_bytes, 1024 * 1024, 10).unwrap();
        let rows = group_spans_into_rows(&doc.pages[0], 1, 2.0, Some(35.0), Some(420.0));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].line_num, 1);
        assert_eq!(rows[0].text(), "Date Description Amount");
        assert_eq!(rows[1].line_num, 2);
        assert_eq!(rows[1].text(), "15 Sep TIM HORTONS 4.50");
    }

    #[test]
    fn row_grouping_drops_spans_with_non_finite_coordinates() {
        let span = |x: f32, y: f32, text: &str| PositionedSpan {
            page: 1,
            x,
            y,
            text: text.to_string(),
        };
        let spans = vec![
            span(50.0, 700.0, "Date"),
            span(f32::NAN, 700.0, "BAD_X"),
            span(120.0, f32::NAN, "BAD_Y"),
            span(120.0, f32::INFINITY, "INF_Y"),
            span(120.0, 700.0, "Description"),
        ];
        let rows = group_spans_into_rows(&spans, 1, 3.0, None, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text(), "Date Description");
    }

    #[test]
    fn form_xobject_text_is_extracted_and_decompression_is_bounded() {
        let build = |form_text: &str, compress: bool| {
            let mut doc = Document::with_version("1.5");
            let pages_id = doc.new_object_id();
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let form_ops = format!("BT /F1 10 Tf 1 0 0 1 50 700 Tm ({form_text}) Tj ET");
            let mut form = lopdf::Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                },
                form_ops.into_bytes(),
            );
            if compress {
                form.compress().unwrap();
            }
            let form_id = doc.add_object(form);
            let resources_id = doc.add_object(dictionary! {
                "Font" => dictionary! { "F1" => font_id },
                "XObject" => dictionary! { "Fm1" => form_id },
            });
            let content_id = doc.add_object(lopdf::Stream::new(
                dictionary! {},
                b"q 1 0 0 1 10 0 cm /Fm1 Do Q BT /F1 10 Tf 1 0 0 1 50 600 Tm (AFTER) Tj ET"
                    .to_vec(),
            ));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "Resources" => resources_id,
                "Contents" => content_id,
            });
            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(page_id)],
                    "Count" => 1,
                }),
            );
            let catalog_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            doc.trailer.set("Root", catalog_id);
            let mut out = Vec::new();
            doc.save_to(&mut out).unwrap();
            out
        };

        let small = build("INSIDE FORM", true);
        let doc = extract_pdf_spans_lopdf(&small, 1024 * 1024, 10).unwrap();
        let texts: Vec<(&str, f32)> = doc.pages[0]
            .iter()
            .map(|s| (s.text.as_str(), s.x))
            .collect();
        assert_eq!(texts, vec![("INSIDE FORM", 60.0), ("AFTER", 50.0)]);

        // A form stream that inflates far beyond the configured byte limit is not expanded.
        let bomb = build(&"A".repeat(4 * 1024 * 1024), true);
        assert!(bomb.len() < 64 * 1024);
        let doc = extract_pdf_spans_lopdf(&bomb, 64 * 1024, 10).unwrap();
        let texts: Vec<&str> = doc.pages[0].iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["AFTER"]);
    }

    #[test]
    fn repeatedly_invoked_nested_forms_are_bounded() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let form = |ops: Vec<u8>| {
            lopdf::Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                },
                ops,
            )
        };
        let mut xobjects = Dictionary::new();
        let leaf = doc.add_object(form(b"q BT /F1 10 Tf 1 0 0 1 50 700 Tm (X) Tj ET".to_vec()));
        xobjects.set("Fm0", leaf);
        for level in 1..=7 {
            let ops = format!("/Fm{} Do ", level - 1).repeat(16).into_bytes();
            let id = doc.add_object(form(ops));
            xobjects.set(format!("Fm{level}"), id);
        }
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
            "XObject" => xobjects,
        });
        let content_id = doc.add_object(lopdf::Stream::new(
            dictionary! {},
            b"/Fm7 Do BT /F1 10 Tf 1 0 0 1 50 600 Tm (AFTER) Tj ET".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Resources" => resources_id,
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let started = std::time::Instant::now();
        let extracted = extract_pdf_spans_lopdf(&bytes, 1024 * 1024, 10).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        let spans = &extracted.pages[0];
        assert!(spans.len() <= 4096);
        let after = spans.iter().find(|s| s.text == "AFTER").unwrap();
        assert_eq!((after.x, after.y), (50.0, 600.0));
    }
}

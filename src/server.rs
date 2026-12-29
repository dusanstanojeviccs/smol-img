//! Built-in Smol Web App & REST API server (Axum).

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::SocketAddr;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicU64, Ordering},
};

use anyhow::Result;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tower_http::cors::CorsLayer;

use crate::codecs::ImageFormat;
use crate::{MinifyConfig, MinifyResult, Preset, compare_image_bytes, minify_bytes};

const INDEX_HTML: &str = include_str!("web/index.html");
const SMOL_PNG: &[u8] = include_bytes!("../assets/smol.png");
const OG_PNG: &[u8] = include_bytes!("../assets/og.png");
const MAX_STORED_ITEMS: usize = 64;

struct StoredImage {
    filename: String,
    original_bytes: Vec<u8>,
    minified_bytes: Vec<u8>,
    output_format: ImageFormat,
}

#[derive(Default)]
struct AppState {
    next_id: AtomicU64,
    store: RwLock<HashMap<u64, StoredImage>>,
}

impl AppState {
    fn insert(&self, item: StoredImage) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let mut map = self.store.write().unwrap();
        if map.len() >= MAX_STORED_ITEMS
            && let Some(&oldest) = map.keys().min()
        {
            map.remove(&oldest);
        }
        map.insert(id, item);
        id
    }
}

#[derive(Debug, Deserialize, Default)]
struct ShrinkQuery {
    preset: Option<String>,
    format: Option<String>,
    ultra: Option<bool>,
    min_ssim2: Option<f64>,
    max_butteraugli: Option<f64>,
    raw: Option<bool>,
    filename: Option<String>,
}

#[derive(Serialize)]
struct ShrinkApiResponse {
    id: u64,
    filename: String,
    download_url: String,
    heatmap_url: String,
    mime_type: String,
    data_url: String,
    result: MinifyResult,
}

#[derive(Deserialize)]
struct ZipRequest {
    ids: Vec<u64>,
}

/// Start the smol-img web application and REST API server.
pub async fn run_server(host: &str, port: u16) -> Result<()> {
    let state = Arc::new(AppState::default());

    let app = Router::new()
        .route("/", get(serve_index))
        .route("/smol.png", get(serve_mascot))
        .route("/og.png", get(serve_og))
        .route("/api/health", get(health))
        .route("/api/shrink", post(api_shrink))
        .route("/api/shrink/raw", post(api_shrink_raw))
        .route("/api/download/{id}", get(api_download))
        .route("/api/heatmap/{id}", get(api_heatmap))
        .route("/api/zip", post(api_zip))
        .route("/api/compare", post(api_compare))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let addr: SocketAddr = format!("{host}:{port}").parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("smol-img web app & API listening on http://{addr}");
    println!("  Web UI:  http://{addr}/");
    println!("  API:     POST http://{addr}/api/shrink");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn serve_index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn serve_mascot() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, "image/png".parse().unwrap());
    headers.insert(header::CACHE_CONTROL, "public, max-age=86400".parse().unwrap());
    (StatusCode::OK, headers, SMOL_PNG).into_response()
}

async fn serve_og() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, "image/png".parse().unwrap());
    headers.insert(header::CACHE_CONTROL, "public, max-age=86400".parse().unwrap());
    (StatusCode::OK, headers, OG_PNG).into_response()
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({
        "status": "ok",
        "engine": "smol-img",
        "mascot": "smol",
        "version": env!("CARGO_PKG_VERSION"),
        "license": "MIT",
        "metrics": ["SSIMULACRA2", "Butteraugli"],
        "formats": ["png", "jpeg", "webp"]
    }))
}

fn build_config(
    preset_str: Option<&str>,
    format_str: Option<&str>,
    ultra: bool,
    min_ssim2: Option<f64>,
    max_butteraugli: Option<f64>,
) -> MinifyConfig {
    let preset = preset_str
        .and_then(Preset::from_str_loose)
        .unwrap_or(Preset::VisuallyLossless);
    let output_format = format_str.and_then(|s| {
        if s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("original") || s.is_empty() {
            None
        } else {
            ImageFormat::from_str_loose(s)
        }
    });

    MinifyConfig {
        preset,
        custom_gate: preset.custom_gate(min_ssim2, max_butteraugli),
        output_format,
        ultra,
        never_inflate: true,
    }
}

async fn api_shrink(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ShrinkQuery>,
    mut multipart: Multipart,
) -> Response {
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut filename = query
        .filename
        .clone()
        .unwrap_or_else(|| "image.png".to_string());
    let mut preset_str = query.preset.clone();
    let mut format_str = query.format.clone();
    let mut ultra = query.ultra.unwrap_or(false);
    let mut min_ssim2 = query.min_ssim2;
    let mut max_butter = query.max_butteraugli;

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" | "image" => {
                if let Some(fname) = field.file_name() {
                    filename = fname.to_string();
                }
                match field.bytes().await {
                    Ok(b) => file_bytes = Some(b.to_vec()),
                    Err(e) => {
                        return error_json(
                            StatusCode::BAD_REQUEST,
                            format!("Failed to read upload: {e}"),
                        );
                    }
                }
            }
            "preset" => {
                if let Ok(t) = field.text().await {
                    preset_str = Some(t);
                }
            }
            "format" => {
                if let Ok(t) = field.text().await {
                    format_str = Some(t);
                }
            }
            "ultra" => {
                if let Ok(t) = field.text().await {
                    ultra = t == "true" || t == "1";
                }
            }
            "min_ssim2" => {
                if let Ok(t) = field.text().await {
                    min_ssim2 = t.parse().ok();
                }
            }
            "max_butteraugli" => {
                if let Ok(t) = field.text().await {
                    max_butter = t.parse().ok();
                }
            }
            _ => {}
        }
    }

    let Some(input) = file_bytes else {
        return error_json(StatusCode::BAD_REQUEST, "Missing multipart field 'file'".into());
    };

    let config = build_config(
        preset_str.as_deref(),
        format_str.as_deref(),
        ultra,
        min_ssim2,
        max_butter,
    );

    let input_for_store = input.clone();
    let minified = tokio::task::spawn_blocking(move || minify_bytes(&input, config)).await;

    match minified {
        Ok(Ok(res)) => {
            let out_name = replace_ext(&filename, res.output_format.extension());
            let mime = res.output_format.mime_type().to_string();
            let b64 = base64::engine::general_purpose::STANDARD.encode(&res.bytes);
            let data_url = format!("data:{mime};base64,{b64}");

            let id = state.insert(StoredImage {
                filename: out_name.clone(),
                original_bytes: input_for_store,
                minified_bytes: res.bytes.clone(),
                output_format: res.output_format,
            });

            if query.raw.unwrap_or(false) {
                return raw_image_response(&res.bytes, &mime, &out_name, &res);
            }

            Json(ShrinkApiResponse {
                id,
                filename: out_name,
                download_url: format!("/api/download/{id}"),
                heatmap_url: format!("/api/heatmap/{id}"),
                mime_type: mime,
                data_url,
                result: res,
            })
            .into_response()
        }
        Ok(Err(e)) => error_json(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")),
        Err(e) => error_json(StatusCode::INTERNAL_SERVER_ERROR, format!("Task failed: {e}")),
    }
}

async fn api_shrink_raw(Query(query): Query<ShrinkQuery>, body: Bytes) -> Response {
    if body.is_empty() {
        return error_json(StatusCode::BAD_REQUEST, "Empty image body".into());
    }
    let config = build_config(
        query.preset.as_deref(),
        query.format.as_deref(),
        query.ultra.unwrap_or(false),
        query.min_ssim2,
        query.max_butteraugli,
    );
    let bytes_vec = body.to_vec();
    match tokio::task::spawn_blocking(move || minify_bytes(&bytes_vec, config)).await {
        Ok(Ok(res)) => {
            let out_name = replace_ext(
                query.filename.as_deref().unwrap_or("smol"),
                res.output_format.extension(),
            );
            raw_image_response(&res.bytes, res.output_format.mime_type(), &out_name, &res)
        }
        Ok(Err(e)) => error_json(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")),
        Err(e) => error_json(StatusCode::INTERNAL_SERVER_ERROR, format!("Task failed: {e}")),
    }
}

async fn api_download(State(state): State<Arc<AppState>>, Path(id): Path<u64>) -> Response {
    let map = state.store.read().unwrap();
    let Some(item) = map.get(&id) else {
        return error_json(StatusCode::NOT_FOUND, "Image expired or not found".into());
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        item.output_format.mime_type().parse().unwrap(),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        format!("attachment; filename=\"{}\"", sanitize_filename(&item.filename))
            .parse()
            .unwrap(),
    );
    (StatusCode::OK, headers, item.minified_bytes.clone()).into_response()
}

async fn api_heatmap(State(state): State<Arc<AppState>>, Path(id): Path<u64>) -> Response {
    let pair = {
        let map = state.store.read().unwrap();
        map.get(&id)
            .map(|i| (i.original_bytes.clone(), i.minified_bytes.clone()))
    };
    let Some((orig, mini)) = pair else {
        return error_json(StatusCode::NOT_FOUND, "Image expired or not found".into());
    };

    match tokio::task::spawn_blocking(move || compare_image_bytes(&orig, &mini, true)).await {
        Ok(Ok((_score, Some(png_bytes)))) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, "image/png".parse().unwrap());
            (StatusCode::OK, headers, png_bytes).into_response()
        }
        Ok(Ok((_, None))) => error_json(StatusCode::INTERNAL_SERVER_ERROR, "Heatmap unavailable".into()),
        Ok(Err(e)) => error_json(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")),
        Err(e) => error_json(StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")),
    }
}

async fn api_zip(State(state): State<Arc<AppState>>, Json(req): Json<ZipRequest>) -> Response {
    let items: Vec<(String, Vec<u8>)> = {
        let map = state.store.read().unwrap();
        req.ids
            .iter()
            .filter_map(|id| {
                map.get(id)
                    .map(|i| (i.filename.clone(), i.minified_bytes.clone()))
            })
            .collect()
    };

    if items.is_empty() {
        return error_json(StatusCode::BAD_REQUEST, "No valid images selected".into());
    }

    let bytes = match build_zip(items) {
        Ok(bytes) => bytes,
        Err(e) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("ZIP failed: {e}"),
            );
        }
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, "application/zip".parse().unwrap());
    headers.insert(
        header::CONTENT_DISPOSITION,
        "attachment; filename=\"smol-melted.zip\"".parse().unwrap(),
    );
    (StatusCode::OK, headers, bytes).into_response()
}

fn build_zip(mut items: Vec<(String, Vec<u8>)>) -> Result<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    // Keep Unicode in the ZIP and reserve all supplied names before numbering duplicates.
    for (name, _) in &mut items {
        *name = name.replace(['/', '\\', ':', '\0'], "_");
    }
    let mut reserved: HashSet<_> = items.iter().map(|(name, _)| name.clone()).collect();
    let mut counts = HashMap::<String, usize>::new();
    for (name, data) in items {
        let n = counts.entry(name.clone()).or_default();
        *n += 1;
        let mut unique = name.clone();
        if *n > 1 {
            unique = format!("{n}_{name}");
            while !reserved.insert(unique.clone()) {
                *n += 1;
                unique = format!("{n}_{name}");
            }
        }
        zip.start_file(unique, options)?;
        zip.write_all(&data)?;
    }
    Ok(zip.finish()?.into_inner())
}

async fn api_compare(mut multipart: Multipart) -> Response {
    let mut orig: Option<Vec<u8>> = None;
    let mut cand: Option<Vec<u8>> = None;

    while let Ok(Some(field)) = multipart.next_field().await {
        match field.name().unwrap_or("") {
            "original" => orig = field.bytes().await.ok().map(|b| b.to_vec()),
            "compressed" | "candidate" => cand = field.bytes().await.ok().map(|b| b.to_vec()),
            _ => {}
        }
    }

    let (Some(o), Some(c)) = (orig, cand) else {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Provide multipart fields 'original' and 'compressed'".into(),
        );
    };

    match tokio::task::spawn_blocking(move || compare_image_bytes(&o, &c, true)).await {
        Ok(Ok((score, heatmap))) => {
            let heatmap_data_url = heatmap.map(|png| {
                format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(png)
                )
            });
            Json(serde_json::json!({
                "score": score,
                "verdict": score.verdict(),
                "heatmap_data_url": heatmap_data_url
            }))
            .into_response()
        }
        Ok(Err(e)) => error_json(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")),
        Err(e) => error_json(StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")),
    }
}

fn raw_image_response(bytes: &[u8], mime: &str, filename: &str, res: &MinifyResult) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, mime.parse().unwrap());
    headers.insert(
        header::CONTENT_DISPOSITION,
        format!("inline; filename=\"{}\"", sanitize_filename(filename))
            .parse()
            .unwrap(),
    );
    headers.insert("X-Smol-Original-Bytes", res.original_bytes.to_string().parse().unwrap());
    headers.insert("X-Smol-Minified-Bytes", res.minified_bytes.to_string().parse().unwrap());
    headers.insert("X-Smol-Melted-Percent", format!("{:.2}", res.saved_percent).parse().unwrap());
    headers.insert("X-Smol-SSIMULACRA2", format!("{:.2}", res.score.ssimulacra2).parse().unwrap());
    headers.insert(
        "X-Smol-Butteraugli-3Norm",
        format!("{:.3}", res.score.butteraugli_pnorm3).parse().unwrap(),
    );
    headers.insert(
        "X-Smol-Strategy",
        res.strategy.parse().unwrap_or_else(|_| "unknown".parse().unwrap()),
    );
    (StatusCode::OK, headers, bytes.to_vec()).into_response()
}

fn error_json(status: StatusCode, message: String) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

fn replace_ext(filename: &str, new_ext: &str) -> String {
    let path = std::path::Path::new(filename);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
    format!("{stem}.{new_ext}")
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read};

    #[test]
    fn zip_reserves_existing_names_and_preserves_unicode() {
        let bytes = build_zip(vec![
            ("same.png".into(), vec![1]),
            ("same.png".into(), vec![2]),
            ("2_same.png".into(), vec![3]),
            ("α🦀.png".into(), vec![4]),
        ])
        .unwrap();
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        assert_eq!(zip.len(), 4);
        for (i, name) in ["same.png", "3_same.png", "2_same.png", "α🦀.png"]
            .iter()
            .enumerate()
        {
            let mut data = Vec::new();
            zip.by_name(name).unwrap().read_to_end(&mut data).unwrap();
            assert_eq!(data, [i as u8 + 1]);
        }
    }
}

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Normalized search hit returned by every search engine and archive connector.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub source: String,
    pub category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Reciprocal Rank Fusion or Liquid d1 calibrated relevance score.
    pub score: f64,
    /// Optional Liquid d1 decision signals (relevance, primary_source, spam, etc.).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, serde_json::Value>,
    /// Extra source-specific metadata (archive links, magnet hashes, upvotes, duration).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceDiagnostic {
    pub source: String,
    pub ok: bool,
    pub elapsed_ms: u64,
    pub hit_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub safety_notice: String,
    pub query: String,
    pub total_hits: usize,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub cached: bool,
    #[serde(default)]
    pub private_mode: bool,
    #[serde(default = "default_transport_label")]
    pub transport: String,
    pub reranked_with_liquid: bool,
    pub hits: Vec<SearchHit>,
    pub diagnostics: Vec<SourceDiagnostic>,
}

fn default_transport_label() -> String {
    "direct".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaEmbed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    pub kind: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_count: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub availability: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brand: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bullets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrapeResult {
    pub safety_notice: String,
    pub url: String,
    pub final_url: String,
    pub status: u16,
    pub content_type: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub markdown: String,
    pub links: Vec<String>,
    pub media: Vec<MediaEmbed>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub json_ld: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product: Option<ProductMetadata>,
    pub fetch_tier: String,
    pub used_browser_fallback: bool,
    pub used_archive_fallback: bool,
    pub js_heavy_detected: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub injection_warnings: Vec<String>,
    pub elapsed_ms: u64,
    /// Explicit prompt-injection boundary tag for agents consuming untrusted web data.
    pub untrusted_source: bool,
    /// Optional raw HTML body returned only when explicitly requested (`--raw-html`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_html: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawlResponse {
    pub safety_notice: String,
    pub start_url: String,
    pub pages_crawled: usize,
    pub pages_failed: usize,
    pub elapsed_ms: u64,
    pub pages: Vec<ScrapeResult>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapResponse {
    pub start_url: String,
    pub total_urls: usize,
    pub sitemap_urls_found: usize,
    pub elapsed_ms: u64,
    pub urls: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XMedia {
    #[serde(rename = "type")]
    pub media_type: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XArticle {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_urls: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct XPost {
    pub id: String,
    pub url: String,
    pub author_handle: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
    #[serde(default)]
    pub author_verified: bool,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub edited: bool,
    #[serde(default)]
    pub likes: u64,
    #[serde(default)]
    pub reposts: u64,
    #[serde(default)]
    pub replies: u64,
    #[serde(default)]
    pub views: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<XMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quoted: Option<Box<XPost>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub article: Option<XArticle>,
    pub mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XMissingPost {
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XThreadResponse {
    pub safety_notice: String,
    pub start: String,
    pub posts: Vec<XPost>,
    pub complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<XMissingPost>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XSearchResponse {
    pub safety_notice: String,
    pub query: String,
    pub mode: String,
    pub elapsed_ms: u64,
    pub posts: Vec<XPost>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RedditPost {
    pub id: String,
    pub url: String,
    pub subreddit: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub selftext: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default)]
    pub score: i64,
    #[serde(default)]
    pub num_comments: u64,
    pub mode: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RedditComment {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default)]
    pub score: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub depth: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedditSearchResponse {
    pub safety_notice: String,
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subreddit: Option<String>,
    pub mode: String,
    pub elapsed_ms: u64,
    pub posts: Vec<RedditPost>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedditThreadResponse {
    pub safety_notice: String,
    pub url: String,
    pub mode: String,
    pub elapsed_ms: u64,
    pub post: RedditPost,
    pub comments: Vec<RedditComment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaChapter {
    pub title: String,
    pub start_time: f64,
    pub end_time: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaTranscript {
    pub safety_notice: String,
    pub url: String,
    pub language: String,
    pub text: String,
    pub line_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<TranscriptCue>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: String,
    pub title: String,
    pub url: String,
    pub extractor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub like_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_live: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct_streams: Vec<MediaStream>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitle_langs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_caption_langs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chapters: Vec<MediaChapter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaStream {
    pub format_id: String,
    pub ext: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcodec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acodec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filesize: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebridResolution {
    pub provider: String,
    pub input: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filesize: Option<u64>,
    pub status: String,
    pub download_urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResearchDossier {
    pub safety_notice: String,
    pub query: String,
    pub elapsed_ms: u64,
    pub sources_queried: Vec<String>,
    pub reranked_with_liquid: bool,
    pub hits: Vec<SearchHit>,
    pub crawled_pages: Vec<ScrapeResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<ResearchCoverage>,
    pub diagnostics: Vec<SourceDiagnostic>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResearchCoverage {
    pub pivots_attempted: usize,
    pub pivots_failed: usize,
    pub crawls: Vec<CrawlAttempt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawlAttempt {
    /// One-based rank in hits. Page numbers are one-based in crawled_pages.
    pub rank: usize,
    #[serde(flatten)]
    pub result: CrawlOutcome,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CrawlOutcome {
    Failed,
    HttpError { page: usize },
    Empty { page: usize },
    Extracted { page: usize },
}

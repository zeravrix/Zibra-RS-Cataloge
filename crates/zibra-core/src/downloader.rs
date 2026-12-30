use crate::archive::{ArchiveImage, ChapterArchive};
use crate::models::{Chapter, DownloadedChapter, Manga, MangaPage};
use crate::settings::DEFAULT_USER_AGENT;
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

const MAX_FINISHED_JOBS: usize = 40;
pub const MAX_SAFE_IMAGE_BYTES: u64 = 256 * 1024 * 1024; // 256 MB guard against decompression bombs

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadStatus {
    Queued,
    Downloading { completed_pages: usize, total_pages: usize },
    Completed { archive_path: PathBuf },
    Failed { error: String },
}

#[derive(Debug, Clone)]
pub struct DownloadJobState {
    pub manga: Manga,
    pub chapter: Chapter,
    pub status: DownloadStatus,
}

#[derive(Clone)]
pub struct DesktopDownloader {
    downloads_dir: PathBuf,
    client: reqwest::Client,
    jobs: Arc<RwLock<Vec<DownloadJobState>>>,
    abort_handles: Arc<Mutex<HashMap<String, Vec<tokio::task::AbortHandle>>>>,
    semaphore: Arc<Semaphore>,
}

impl DesktopDownloader {
    pub fn new(app_dir: &Path, max_concurrent: usize) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(45))
            .redirect(crate::net::redirect_policy())
            .user_agent(DEFAULT_USER_AGENT)
            .build()
            .unwrap_or_default();

        Self::new_with_client(app_dir, max_concurrent, client)
    }

    pub fn new_with_client(app_dir: &Path, max_concurrent: usize, client: reqwest::Client) -> Self {
        let downloads_dir = app_dir.join("downloads");
        let _ = fs::create_dir_all(&downloads_dir);

        Self {
            downloads_dir,
            client,
            jobs: Arc::new(RwLock::new(Vec::new())),
            abort_handles: Arc::new(Mutex::new(HashMap::new())),
            semaphore: Arc::new(Semaphore::new(max_concurrent.max(1))),
        }
    }

    pub fn downloads_dir(&self) -> &Path {
        &self.downloads_dir
    }

    pub fn resolve_chapter_paths(
        &self,
        manga: &Manga,
        chapter: &Chapter,
    ) -> anyhow::Result<(PathBuf, PathBuf, PathBuf)> {
        let safe_manga = sanitize_filename(&manga.title);
        let safe_chapter = sanitize_filename(&chapter.title);
        if matches!(safe_manga.as_str(), "." | "..") || matches!(safe_chapter.as_str(), "." | "..") {
            anyhow::bail!("Refusing unsafe dot-segment path in download");
        }
        let stem = chapter_archive_stem(&safe_chapter, &chapter.id);
        let manga_dir = self.downloads_dir.join(&safe_manga);
        if manga_dir.parent() != Some(self.downloads_dir.as_path()) {
            anyhow::bail!("Manga download path escaped downloads directory");
        }
        let temp_dir = manga_dir.join(format!(".tmp_{}", stem));
        let target_cbz = manga_dir.join(format!("{}.cbz", stem));
        if target_cbz.parent() != Some(manga_dir.as_path()) {
            anyhow::bail!("Chapter download path escaped manga directory");
        }
        Ok((manga_dir, temp_dir, target_cbz))
    }

    pub fn jobs(&self) -> Vec<DownloadJobState> {
        self.jobs.read().clone()
    }

    /// Every saved `.cbz` with its manga folder.
    fn archives(&self) -> impl Iterator<Item = (PathBuf, PathBuf)> {
        fs::read_dir(&self.downloads_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|m| m.path().is_dir() && !m.file_name().to_string_lossy().starts_with('.'))
            .flat_map(|m| {
                let dir = m.path();
                fs::read_dir(&dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|c| c.path())
                    .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("cbz"))
                    .map(move |p| (dir.clone(), p))
            })
    }

    fn describe_archive(dir: PathBuf, path: PathBuf) -> DownloadedChapter {
        let (manifest, page_count) = ChapterArchive::manifest_and_page_count(&path).unwrap_or_default();
        let manifest: serde_json::Value = manifest
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let text = |key: &str| manifest.get(key).and_then(|v| v.as_str()).map(str::to_string);
        let folder = dir.file_name().unwrap_or_default().to_string_lossy().to_string();
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let downloaded_at = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        DownloadedChapter {
            manga_id: text("mangaId").unwrap_or_else(|| folder.clone()),
            source_id: text("sourceId").unwrap_or_else(|| "LOCAL_FILES".to_string()),
            manga_title: text("mangaTitle").unwrap_or(folder),
            manga_cover_url: find_local_cover(&dir)
                .map(|p| p.to_string_lossy().to_string())
                .or_else(|| text("mangaCoverUrl")),
            chapter_id: text("chapterId").unwrap_or_else(|| path.to_string_lossy().to_string()),
            chapter_title: text("chapterTitle").unwrap_or(stem),
            number: manifest.get("chapterNumber").and_then(|v| v.as_f64()).map(|n| n as f32),
            directory: dir,
            page_count,
            downloaded_at,
            archive_path: Some(path),
        }
    }

    pub fn list_downloaded(&self) -> Vec<DownloadedChapter> {
        let mut results: Vec<_> = self.archives().map(|(d, p)| Self::describe_archive(d, p)).collect();
        results.sort_by_key(|a| std::cmp::Reverse(a.downloaded_at));
        results
    }

    pub fn find_downloaded_chapter(&self, chapter_id: &str) -> Option<DownloadedChapter> {
        self.archives()
            .map(|(d, p)| Self::describe_archive(d, p))
            .find(|d| d.chapter_id == chapter_id)
    }

    pub fn delete_downloaded(&self, archive_path: &Path) -> anyhow::Result<()> {
        let root_canon = fs::canonicalize(&self.downloads_dir)?;
        let target_canon = fs::canonicalize(archive_path)?;
        if !target_canon.starts_with(&root_canon) || target_canon == root_canon {
            anyhow::bail!("Refusing to delete path outside downloads directory");
        }
        if target_canon.extension().and_then(|e| e.to_str()) != Some("cbz") {
            anyhow::bail!("Refusing to delete non-CBZ file");
        }
        fs::remove_file(&target_canon)?;
        {
            let mut jobs = self.jobs.write();
            jobs.retain(|j| match &j.status {
                DownloadStatus::Completed { archive_path: p } => {
                    fs::canonicalize(p).ok().as_ref() != Some(&target_canon) && p != archive_path
                }
                _ => true,
            });
        }
        if let Some(parent) = target_canon.parent() {
            if parent != root_canon {
                let has_remaining_cbz = fs::read_dir(parent)
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .any(|e| e.path().extension().and_then(|ext| ext.to_str()) == Some("cbz"));
                if !has_remaining_cbz {
                    if let Some(cover) = find_local_cover(parent) {
                        let _ = fs::remove_file(cover);
                    }
                    let _ = fs::remove_dir(parent); // remove if now empty
                }
            }
        }
        Ok(())
    }

    pub fn cancel_download(&self, chapter_id: &str) -> bool {
        let handles = self.abort_handles.lock().remove(chapter_id);
        let had_handles = if let Some(list) = handles {
            for h in list {
                h.abort();
            }
            true
        } else {
            false
        };
        let mut jobs = self.jobs.write();
        let before = jobs.len();
        jobs.retain(|j| j.chapter.id != chapter_id);
        had_handles || jobs.len() != before
    }

    pub fn local_pages(&self, dl: &DownloadedChapter) -> Vec<MangaPage> {
        let Some(ref archive_path) = dl.archive_path else {
            return Vec::new();
        };
        let Ok(entries) = ChapterArchive::image_entries(archive_path) else {
            return Vec::new();
        };
        entries
            .into_iter()
            .enumerate()
            .map(|(idx, entry)| {
                let uri = format!("cbz://{}!{}", archive_path.to_string_lossy(), entry);
                MangaPage::new(idx, uri, None)
            })
            .collect()
    }

    pub async fn download_chapter(
        &self,
        manga: Manga,
        chapter: Chapter,
        pages: Vec<MangaPage>,
    ) -> anyhow::Result<PathBuf> {
        if pages.is_empty() {
            anyhow::bail!("No pages returned for chapter {}", chapter.title);
        }

        {
            let mut jobs = self.jobs.write();
            jobs.retain(|j| j.chapter.id != chapter.id);
            Self::prune_finished_jobs(&mut jobs);
            jobs.push(DownloadJobState {
                manga: manga.clone(),
                chapter: chapter.clone(),
                status: DownloadStatus::Downloading {
                    completed_pages: 0,
                    total_pages: pages.len(),
                },
            });
        }

        let chapter_id = chapter.id.clone();
        let result = self.run_download(manga, chapter, pages).await;
        self.abort_handles.lock().remove(&chapter_id);
        self.update_status(
            &chapter_id,
            match &result {
                Ok(path) => DownloadStatus::Completed { archive_path: path.clone() },
                Err(e) => DownloadStatus::Failed { error: e.to_string() },
            },
        );
        result
    }

    async fn run_download(
        &self,
        manga: Manga,
        chapter: Chapter,
        pages: Vec<MangaPage>,
    ) -> anyhow::Result<PathBuf> {
        // Komga and Kavita live on the home network, everything else must not reach it.
        let self_hosted = matches!(manga.source_id.as_str(), "KOMGA" | "KAVITA");
        let (manga_dir, temp_dir, target_cbz) = self.resolve_chapter_paths(&manga, &chapter)?;
        fs::create_dir_all(&temp_dir)?;
        self.ensure_local_cover(&manga, &manga_dir).await;

        let total = pages.len();
        let completed_counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut join_handles = Vec::with_capacity(total);
        let mut abort_list = Vec::with_capacity(total);

        for (idx, page) in pages.into_iter().enumerate() {
            let dl_self = self.clone();
            let sem = self.semaphore.clone();
            let temp_dir_clone = temp_dir.clone();
            let ch_id = chapter.id.clone();
            let counter = completed_counter.clone();

            let handle = tokio::spawn(async move {
                let _permit = sem.acquire().await?;
                // Pages saved by an earlier failed try are reused.
                // shortcut: matched by page number, clear the folder if a site reorders pages.
                let saved = ["jpg", "png", "webp", "gif", "bmp", "ico", "avif"]
                    .iter()
                    .map(|ext| temp_dir_clone.join(format!("{:04}.{}", idx + 1, ext)))
                    .find(|p| p.is_file());
                let file_path = match saved {
                    Some(path) => path,
                    None => {
                        if !self_hosted && crate::net::reaches_private(&page.image_url).await {
                            anyhow::bail!("Page {} points at a private network address", idx + 1);
                        }
                        let bytes = dl_self.fetch_page_with_retry(&page).await?;
                        if is_html_or_challenge(&bytes) {
                            anyhow::bail!("Page {} returned an HTML challenge instead of image bytes", idx + 1);
                        }
                        let path = temp_dir_clone.join(format!("{:04}.{}", idx + 1, detect_image_ext(&bytes)));
                        let (part, target) = (path.with_extension("part"), path.clone());
                        tokio::task::spawn_blocking(move || {
                            fs::write(&part, &bytes).and_then(|()| fs::rename(&part, &target))
                        })
                        .await??;
                        path
                    }
                };
                let entry_name = file_path.file_name().unwrap_or_default().to_string_lossy().to_string();

                let done = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                dl_self.update_status(
                    &ch_id,
                    DownloadStatus::Downloading {
                        completed_pages: done,
                        total_pages: total,
                    },
                );

                Ok::<ArchiveImage, anyhow::Error>(ArchiveImage { entry_name, file_path })
            });
            abort_list.push(handle.abort_handle());
            join_handles.push(handle);
        }

        self.abort_handles.lock().insert(chapter.id.clone(), abort_list.clone());
        let cancelled = || !self.jobs.read().iter().any(|j| j.chapter.id == chapter.id);
        // A cancel that arrived while the cover was loading found no handles to stop.
        if cancelled() {
            abort_list.iter().for_each(|h| h.abort());
        }

        let mut archive_images = Vec::with_capacity(total);
        let mut errors = Vec::new();
        for handle in join_handles {
            match handle.await {
                Ok(Ok(image)) => archive_images.push(image),
                Ok(Err(e)) => errors.push(e),
                Err(e) if e.is_cancelled() => {}
                Err(e) => errors.push(anyhow::anyhow!("Download worker panicked: {}", e)),
            }
            // Three failures means the site is in trouble, stop asking it.
            if errors.len() == 3 {
                abort_list.iter().for_each(|h| h.abort());
            }
        }
        if cancelled() {
            let _ = fs::remove_dir_all(&temp_dir);
            anyhow::bail!("Cancelled");
        }
        // Finished pages stay in the temp folder for the next try.
        if let Some(e) = errors.into_iter().next() {
            return Err(e);
        }

        let comic_info = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<ComicInfo>\n  <Series>{}</Series>\n  <Title>{}</Title>\n  <PageCount>{}</PageCount>\n</ComicInfo>",
            xml_escape(&manga.title),
            xml_escape(&chapter.title),
            total
        );
        let manifest = serde_json::json!({
            "mangaId": manga.id,
            "sourceId": manga.source_id,
            "mangaTitle": manga.title,
            "mangaCoverUrl": manga.cover_url,
            "chapterId": chapter.id,
            "chapterTitle": chapter.title,
            "chapterNumber": chapter.number,
            "downloadedAt": Utc::now().timestamp_millis(),
        })
        .to_string();

        tokio::task::spawn_blocking(move || {
            ChapterArchive::write(&target_cbz, &archive_images, Some(&comic_info), Some(&manifest))?;
            let _ = fs::remove_dir_all(&temp_dir);
            Ok(target_cbz)
        })
        .await?
    }

    async fn fetch_page_with_retry(&self, page: &MangaPage) -> anyhow::Result<Vec<u8>> {
        let mut last_err = None;
        let referer_candidates = build_image_referers(&page.image_url, page.referer.as_deref());

        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(2u64.pow(attempt))).await;
            }
            match fetch_image_with_referers(
                &self.client,
                &page.image_url,
                &referer_candidates,
                &page.headers,
                64,
            )
            .await
            {
                Ok(b) => return Ok(b),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("Failed to download page")))
    }

    async fn ensure_local_cover(&self, manga: &Manga, manga_dir: &Path) {
        if find_local_cover(manga_dir).is_some() {
            return;
        }
        let Some(ref raw_url) = manga.cover_url else {
            return;
        };
        let cov_url = raw_url.trim();
        if !cov_url.starts_with("http://") && !cov_url.starts_with("https://") {
            return;
        }
        let referers = build_image_referers(cov_url, manga.url.as_deref());
        let headers = HashMap::new();
        if let Ok(bytes) = fetch_image_with_referers(&self.client, cov_url, &referers, &headers, 32).await {
            if !is_html_or_challenge(&bytes) {
                let ext = detect_image_ext(&bytes);
                let target = manga_dir.join(format!("cover.{}", ext));
                let _ = tokio::task::spawn_blocking(move || fs::write(target, &bytes)).await;
            }
        }
    }

    fn update_status(&self, chapter_id: &str, status: DownloadStatus) {
        let mut jobs = self.jobs.write();
        if let Some(job) = jobs.iter_mut().find(|j| j.chapter.id == chapter_id) {
            job.status = status;
        }
    }

    fn prune_finished_jobs(jobs: &mut Vec<DownloadJobState>) {
        let finished_count = jobs
            .iter()
            .filter(|j| matches!(j.status, DownloadStatus::Completed { .. } | DownloadStatus::Failed { .. }))
            .count();
        if finished_count <= MAX_FINISHED_JOBS {
            return;
        }
        let mut to_drop = finished_count - MAX_FINISHED_JOBS;
        jobs.retain(|j| {
            if to_drop > 0
                && matches!(j.status, DownloadStatus::Completed { .. } | DownloadStatus::Failed { .. })
            {
                to_drop -= 1;
                false
            } else {
                true
            }
        });
    }
}

pub fn build_image_referers(image_url: &str, primary_referer: Option<&str>) -> Vec<Option<String>> {
    let mut referer_candidates: Vec<Option<String>> = Vec::new();
    if let Some(r) = primary_referer.map(str::trim).filter(|s| !s.is_empty()) {
        referer_candidates.push(Some(r.to_string()));
        if let Ok(parsed) = url::Url::parse(r) {
            if let Some(host) = parsed.host_str() {
                let root = format!("{}://{}/", parsed.scheme(), host);
                if !referer_candidates.iter().any(|c| c.as_deref() == Some(root.as_str())) {
                    referer_candidates.push(Some(root));
                }
            }
        }
    }
    if let Ok(u) = url::Url::parse(image_url.trim()) {
        if let Some(host) = u.host_str() {
            let origin = format!("{}://{}/", u.scheme(), host);
            if !referer_candidates.iter().any(|c| c.as_deref() == Some(origin.as_str())) {
                referer_candidates.push(Some(origin));
            }
        }
    }
    referer_candidates.push(None);
    referer_candidates
}

const IMAGE_FETCH_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);

pub fn is_transport_failure(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        if let Some(re) = cause.downcast_ref::<reqwest::Error>() {
            re.is_connect() || re.is_timeout() || re.is_request()
        } else {
            false
        }
    })
}

pub async fn fetch_image_with_referers(
    client: &reqwest::Client,
    image_url: &str,
    referers: &[Option<String>],
    extra_headers: &HashMap<String, String>,
    min_bytes: usize,
) -> anyhow::Result<Vec<u8>> {
    let mut last_err = anyhow::anyhow!("Failed to fetch image {}", image_url);
    let deadline = tokio::time::Instant::now() + IMAGE_FETCH_TOTAL_TIMEOUT;

    let has_explicit_ua = extra_headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("user-agent"));
    let has_explicit_cookie = extra_headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("cookie"));

    for ref_opt in referers {
        if tokio::time::Instant::now() >= deadline {
            return Err(last_err);
        }

        let mut req = client
            .get(image_url)
            .header(
                "Accept",
                "image/webp,image/png,image/jpeg,image/gif,image/avif,image/x-icon,image/*,*/*;q=0.8",
            )
            .header("Accept-Language", "en-US,en;q=0.9,ar;q=0.8");
        req = crate::session::apply_host_session_headers(
            req,
            image_url,
            false,
            !has_explicit_ua,
            !has_explicit_cookie,
        );

        for (k, v) in extra_headers {
            if !k.eq_ignore_ascii_case("referer") {
                req = req.header(k, v);
            }
        }
        if let Some(ref r) = ref_opt {
            req = req.header("Referer", r);
        }

        let send_res = match tokio::time::timeout_at(deadline, req.send()).await {
            Ok(res) => res,
            Err(_) => {
                return Err(anyhow::anyhow!(
                    "Image fetch timed out after {}s for {}",
                    IMAGE_FETCH_TOTAL_TIMEOUT.as_secs(),
                    image_url
                ));
            }
        };

        match send_res {
            Ok(resp) if resp.status().is_success() => {
                if let Some(cl) = resp.content_length() {
                    if cl > MAX_SAFE_IMAGE_BYTES {
                        anyhow::bail!("Image response {} exceeds size guard", cl);
                    }
                }
                let bytes_res = match tokio::time::timeout_at(deadline, resp.bytes()).await {
                    Ok(res) => res,
                    Err(_) => {
                        return Err(anyhow::anyhow!(
                            "Image body read timed out after {}s for {}",
                            IMAGE_FETCH_TOTAL_TIMEOUT.as_secs(),
                            image_url
                        ));
                    }
                };
                match bytes_res {
                    Ok(b) if b.len() as u64 > MAX_SAFE_IMAGE_BYTES => {
                        last_err = anyhow::anyhow!("Image response exceeds memory guard");
                    }
                    Ok(b) if b.len() > min_bytes && !is_html_or_challenge(&b) => {
                        return Ok(b.to_vec());
                    }
                    Ok(b) if is_html_or_challenge(&b) => {
                        last_err = anyhow::anyhow!(
                            "Cloudflare/HTML challenge returned for {}",
                            image_url
                        );
                    }
                    Ok(_) => {
                        last_err = anyhow::anyhow!(
                            "Empty or truncated image response for {}",
                            image_url
                        );
                    }
                    Err(e) => {
                        let err = anyhow::Error::from(e);
                        if is_transport_failure(&err) {
                            return Err(err);
                        }
                        last_err = err;
                    }
                }
            }
            Ok(resp) => {
                let status = resp.status();
                last_err = anyhow::anyhow!("HTTP {} fetching image {}", status, image_url);
                // Only 401/403 (or 406) are hotlink/referer rejections worth retrying with another Referer.
                if !matches!(status.as_u16(), 401 | 403 | 406) {
                    break;
                }
            }
            Err(e) => {
                // Connection/timeout/TLS errors never succeed by swapping the Referer header.
                return Err(e.into());
            }
        }
    }

    Err(last_err)
}

pub fn has_image_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || bytes.starts_with(&[0x89, b'P', b'N', b'G'])
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || bytes.starts_with(b"GIF8")
        || bytes.starts_with(b"BM")
        || bytes.starts_with(&[0x00, 0x00, 0x01, 0x00])
        || (bytes.len() >= 12 && &bytes[4..8] == b"ftyp")
}

pub fn is_html_or_challenge(bytes: &[u8]) -> bool {
    if has_image_magic(bytes) {
        return false;
    }
    let head_len = bytes.len().min(512);
    let head = String::from_utf8_lossy(&bytes[..head_len]).trim_start().to_ascii_lowercase();
    head.starts_with("<!doctype html") || head.starts_with("<html") || head.contains("cloudflare")
}

pub fn detect_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else if bytes.starts_with(b"BM") {
        "bmp"
    } else if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        "ico"
    } else if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        "avif"
    } else {
        "jpg"
    }
}

fn find_local_cover(manga_dir: &Path) -> Option<PathBuf> {
    for ext in ["jpg", "jpeg", "png", "webp", "avif", "gif", "bmp"] {
        let p = manga_dir.join(format!("cover.{}", ext));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn short_id_hash(id: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in id.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:012x}", hash & 0xffff_ffff_ffff)
}

fn chapter_archive_stem(safe_chapter_title: &str, chapter_id: &str) -> String {
    let prefix: String = safe_chapter_title.chars().take(84).collect();
    let suffix = short_id_hash(chapter_id);
    format!("{}_{}", prefix, suffix)
}

pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.chars().all(|c| c == '.') {
        "untitled".to_string()
    } else {
        trimmed.chars().take(100).collect()
    }
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

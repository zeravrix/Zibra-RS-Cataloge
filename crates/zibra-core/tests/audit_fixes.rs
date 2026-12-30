use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zibra_core::*;

fn temp(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("zibra_{name}_{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Serves a small PNG for every path. `/2` fails until `healed` is set, `/cover` is slow.
async fn server(healed: Arc<AtomicBool>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let healed = healed.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                if request.starts_with("GET /cover") {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
                let mut body = vec![0x89, b'P', b'N', b'G'];
                body.resize(200, 0);
                let status = if request.starts_with("GET /2 ") && !healed.load(Ordering::SeqCst) {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    base
}

fn job(base: &str, source: &str) -> (Manga, Chapter, Vec<MangaPage>) {
    let manga = Manga::new("m", "Series", source);
    let chapter = Chapter::new("c", "m", "Chapter 1", Some(1.0), source);
    let pages = (1..=3).map(|i| MangaPage::new(i - 1, format!("{base}/{i}"), None)).collect();
    (manga, chapter, pages)
}

#[tokio::test]
async fn failed_page_keeps_the_others_for_the_next_try() {
    let dir = temp("resume");
    let healed = Arc::new(AtomicBool::new(false));
    let base = server(healed.clone()).await;
    let downloader = DesktopDownloader::new(&dir, 2);
    let (manga, chapter, pages) = job(&base, "KOMGA");

    assert!(downloader.download_chapter(manga.clone(), chapter.clone(), pages.clone()).await.is_err());
    assert!(matches!(downloader.jobs()[0].status, DownloadStatus::Failed { .. }));
    let (_, temp_dir, _) = downloader.resolve_chapter_paths(&manga, &chapter).unwrap();
    assert_eq!(fs::read_dir(&temp_dir).unwrap().count(), 2);

    healed.store(true, Ordering::SeqCst);
    let cbz = downloader.download_chapter(manga, chapter, pages).await.unwrap();
    assert_eq!(downloader.find_downloaded_chapter("c").unwrap().page_count, 3);
    assert!(cbz.is_file() && !temp_dir.exists());
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn website_sources_cannot_reach_the_home_network() {
    let dir = temp("private");
    let base = server(Arc::new(AtomicBool::new(true))).await;
    let (manga, chapter, pages) = job(&base, "zibra:site");
    let error = DesktopDownloader::new(&dir, 2).download_chapter(manga, chapter, pages).await.unwrap_err();
    assert!(error.to_string().contains("private network"), "{error}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn cancel_while_the_cover_loads_stops_the_download() {
    let dir = temp("cancel");
    let base = server(Arc::new(AtomicBool::new(true))).await;
    let downloader = DesktopDownloader::new(&dir, 2);
    let (mut manga, chapter, pages) = job(&base, "KOMGA");
    manga.cover_url = Some(format!("{base}/cover"));
    let worker = downloader.clone();
    let running = tokio::spawn(async move { worker.download_chapter(manga, chapter, pages).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(downloader.cancel_download("c"));
    assert!(running.await.unwrap().is_err());
    assert!(downloader.list_downloaded().is_empty());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn unreadable_settings_are_kept_aside() {
    let dir = temp("settings");
    let file = dir.join("zibra_settings.json");
    fs::write(&file, "{ broken").unwrap();
    AppSettingsStore::new(&dir).load();
    assert_eq!(fs::read_to_string(dir.join("zibra_settings.json.bak")).unwrap(), "{ broken");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn backup_with_bad_settings_changes_nothing() {
    let dir = temp("backup");
    let library = LibraryStore::new(&dir.join("app")).unwrap();
    let manager = BackupManager::new(&dir.join("app"));
    let good = manager.export_backup(&library, &dir.join("good.zip")).unwrap();

    // Same database as the backup above, but with broken settings.
    let mut source = zip::ZipArchive::new(fs::File::open(good).unwrap()).unwrap();
    let bad = dir.join("bad.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&bad).unwrap());
    writer.raw_copy_file(source.by_name("zibra_library.sqlite3").unwrap()).unwrap();
    writer.start_file("zibra_settings.json", zip::write::SimpleFileOptions::default()).unwrap();
    writer.write_all(b"{ broken").unwrap();
    writer.finish().unwrap();

    library.save_favorite(&Manga::new("new", "Added later", "x")).unwrap();
    assert!(manager.import_backup(&library, &bad).is_err());
    assert!(library.is_favorite("new"));
    let _ = fs::remove_dir_all(dir);
}

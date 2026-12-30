//! Live check of every source: logo, latest, cover, chapters, pages. Prints a TSV report.
use std::{sync::Arc, time::Duration};
use tokio::{sync::Semaphore, task::JoinSet, time::timeout};
use zibra_reader::CoverImageCache;
use zibra_sources::{LiveSourceRegistry, Source};

async fn check(src: &dyn Source, cover: &mut Option<String>) -> anyhow::Result<()> {
    let list = src.latest(1).await?;
    let first = list.items.first().ok_or_else(|| anyhow::anyhow!("no titles"))?;
    *cover = list.items.iter().find_map(|m| m.cover_url.clone());
    let chapters = src.chapters(first).await?;
    let chapter = chapters.first().ok_or_else(|| anyhow::anyhow!("no chapters"))?;
    anyhow::ensure!(!src.pages(chapter).await?.is_empty(), "no pages");
    Ok(())
}

async fn image_ok(cache: &CoverImageCache, url: Option<&str>, site: &str) -> bool {
    match url {
        Some(u) => cache.fetch_icon_bytes_with_policy(u, Some(site), false).await.is_ok(),
        None => false,
    }
}

/// Where the home page ends up, so moved sites show in the report.
async fn landing(client: &reqwest::Client, site: &str) -> String {
    match zibra_core::apply_host_session_headers(client.get(site), site, true, true, true).send().await {
        Ok(r) => format!("{} {}", r.status().as_u16(), r.url()),
        Err(e) if e.is_timeout() => "timeout".to_string(),
        Err(_) => "unreachable".to_string(),
    }
}

#[tokio::main]
async fn main() {
    let cache = Arc::new(CoverImageCache::new(&std::env::temp_dir().join("zibra-health")));
    let limit = Arc::new(Semaphore::new(12));
    let mut jobs = JoinSet::new();
    let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().unwrap_or_default();
    let registry = LiveSourceRegistry::new();
    for src in registry.all_sources().iter().filter(|s| !s.icon_url().is_empty()) {
        let src = src.clone();
        let (cache, limit, client) = (cache.clone(), limit.clone(), client.clone());
        jobs.spawn(async move {
            let _permit = limit.acquire_owned().await;
            let site = src.base_url().to_string();
            let logo = image_ok(&cache, Some(&src.icon_url()), &site).await;
            let mut cover_url = None;
            let read = match timeout(Duration::from_secs(60), check(src.as_ref(), &mut cover_url)).await {
                Ok(Ok(())) => "ok".to_string(),
                Ok(Err(e)) => e.to_string().replace(['\t', '\n'], " "),
                Err(_) => "timeout".to_string(),
            };
            let cover = image_ok(&cache, cover_url.as_deref(), &site).await;
            let landed = landing(&client, &site).await;
            format!("{}\t{site}\t{logo}\t{cover}\t{read}\t{landed}", src.id())
        });
    }
    println!("id\turl\tlogo\tcover\tread\tlanded");
    while let Some(row) = jobs.join_next().await {
        match row {
            Ok(row) => println!("{row}"),
            Err(e) => eprintln!("check crashed: {e}"),
        }
    }
}

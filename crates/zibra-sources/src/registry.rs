use crate::engines::{
    asura::AsuraSource,
    azora::AzoraSource,
    dilar::DilarSource,
    flame::FlameComicsSource,
    local::LocalFolderSource,
    madara::MadaraEngine,
    mangadex::MangaDexSource,
    mangaswat::MangaSwatSource,
    servers::SelfHostedServerSource,
    teamx::TeamXSource,
};
use crate::{MangaPageResult, Source};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use zibra_core::SourceTag;

pub struct LiveSourceRegistry {
    sources: Vec<Arc<dyn Source>>,
    source_map: HashMap<String, Arc<dyn Source>>,
}

impl Default for LiveSourceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveSourceRegistry {
    pub fn new() -> Self {
        let b = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(6))
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(10)
            .cookie_store(true)
            .user_agent(zibra_core::DEFAULT_USER_AGENT);
        let client = b.build().unwrap_or_default();
        Self::new_with_client(client)
    }

    pub fn new_with_client(client: reqwest::Client) -> Self {
        Self::new_with_client_and_settings(client, &zibra_core::AppSettings::default())
    }

    pub fn new_with_client_and_settings(
        client: reqwest::Client,
        settings: &zibra_core::AppSettings,
    ) -> Self {
        Self::new_with_client_settings_and_library(client, settings, None)
    }

    pub fn new_with_client_settings_and_library(
        client: reqwest::Client,
        settings: &zibra_core::AppSettings,
        library: Option<Arc<zibra_core::LibraryStore>>,
    ) -> Self {
        let domain_or = |id: &str, default_url: &str| -> String {
            settings
                .custom_source_domains
                .get(id)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| {
                    if s.starts_with("http://") || s.starts_with("https://") {
                        s.to_string()
                    } else {
                        format!("https://{}", s)
                    }
                })
                .unwrap_or_else(|| default_url.to_string())
        };
        let mut sources: Vec<Arc<dyn Source>> = vec![
            Arc::new(
                MangaDexSource::new(client.clone())
                    .with_language(settings.preferred_source_language.clone()),
            ),
            Arc::new(MangaSwatSource::new(client.clone())),
            Arc::new(AzoraSource::new(client.clone()).with_base_url(domain_or("AZORA", "https://azorafly.com"))),
            Arc::new(TeamXSource::new(client.clone()).with_base_url(domain_or("TEAMX", "https://olympustaff.com"))),
            Arc::new(DilarSource::new(client.clone()).with_base_url(domain_or("DILAR", "https://dilar.tube"))),
            Arc::new(MadaraEngine::new(
                "MANGALEK",
                "Mangalek",
                domain_or("MANGALEK", "https://mangaleknet.com"),
                "ar",
                5,
                vec![SourceTag::Arabic, SourceTag::Manhwa, SourceTag::Popular, SourceTag::CloudflareProtected],
                client.clone(),
            )),
            Arc::new(MadaraEngine::new(
                "MANGASPARK",
                "MangaSpark",
                domain_or("MANGASPARK", "https://sparkmanga.net"),
                "ar",
                6,
                vec![SourceTag::Arabic, SourceTag::Manhwa, SourceTag::CloudflareProtected],
                client.clone(),
            )),
            Arc::new(MadaraEngine::new(
                "HIJALA",
                "Hijala",
                domain_or("HIJALA", "https://hijala.com"),
                "ar",
                7,
                vec![SourceTag::Arabic, SourceTag::Manhwa, SourceTag::VerifiedWorking],
                client.clone(),
            )),
            Arc::new(AsuraSource::new(
                domain_or("ASURASCANS", "https://asurascans.com"),
                client.clone(),
            )),
            Arc::new({
                let mut src = FlameComicsSource::new(
                    domain_or("FLAMESCANS", "https://flamecomics.xyz"),
                    client.clone(),
                );
                if let Some(ref lib) = library {
                    src = src.with_library(
                        lib.clone(),
                        settings.pinned_source_ids.contains("FLAMESCANS"),
                    );
                }
                src
            }),
            #[cfg(not(feature = "sfw-only"))]
            Arc::new(
                MadaraEngine::new(
                    "TOONILY",
                    "Toonily",
                    domain_or("TOONILY", "https://toonily.com"),
                    "en",
                    10,
                    vec![SourceTag::English, SourceTag::Manhwa, SourceTag::Webtoon, SourceTag::FastCdn, SourceTag::Nsfw],
                    client.clone(),
                )
                .with_list_path("webtoon"),
            ),
            Arc::new(MadaraEngine::new(
                "LEKMANGA",
                "LekManga",
                domain_or("LEKMANGA", "https://mangaleknet.com"),
                "ar",
                12,
                vec![SourceTag::Arabic, SourceTag::Manhwa, SourceTag::Popular],
                client.clone(),
            )),
            #[cfg(not(feature = "sfw-only"))]
            Arc::new(MadaraEngine::new(
                "ARABTOONS",
                "ArabToons",
                domain_or("ARABTOONS", "https://arabtoons.net"),
                "ar",
                13,
                vec![SourceTag::Arabic, SourceTag::Manhwa, SourceTag::Webtoon, SourceTag::Nsfw],
                client.clone(),
            )),
            Arc::new(MadaraEngine::new(
                "MANHWACLAN",
                "ManhwaClan",
                domain_or("MANHWACLAN", "https://manhwaclan.com"),
                "en",
                14,
                vec![SourceTag::English, SourceTag::Manhwa, SourceTag::Webtoon],
                client.clone(),
            )),
            Arc::new(MadaraEngine::new(
                "KUNMANGA",
                "KunManga",
                domain_or("KUNMANGA", "https://kunmanga.com"),
                "en",
                15,
                vec![SourceTag::English, SourceTag::Manhwa, SourceTag::Manhua],
                client.clone(),
            )),
            Arc::new(LocalFolderSource::new(
                library.as_ref().map(|l| l.root().join("downloads")).unwrap_or_default(),
            )),
            Arc::new(SelfHostedServerSource::new_komga_with_config(
                &settings.komga_server_url,
                &settings.komga_api_key,
                client.clone(),
            )),
            Arc::new(SelfHostedServerSource::new_kavita_with_config(
                &settings.kavita_server_url,
                &settings.kavita_api_key,
                client.clone(),
            )),
        ];

        // Catalog sources never replace hand-written ones that share a host.
        let taken: HashSet<String> = sources.iter().map(|s| crate::catalog::host_key(s.base_url())).collect();
        match crate::catalog::parse(crate::catalog::BUNDLED) {
            Ok(mut records) => {
                if !settings.custom_source_domains.is_empty() {
                    for r in &mut records {
                        let rec_id = r
                            .id
                            .clone()
                            .unwrap_or_else(|| format!("zibra:{}", r.name.to_lowercase()));
                        if let Some(ov) = settings.custom_source_domains.get(&rec_id) {
                            if !ov.trim().is_empty() {
                                r.domain = ov.trim().to_string();
                            }
                        }
                    }
                }
                sources.extend(crate::catalog::build(&records, &client, &taken, 100).0);
            }
            Err(e) => eprintln!("zibra: bundled source catalog is invalid: {e}"),
        }

        #[cfg(feature = "sfw-only")]
        sources.retain(|s| !s.is_nsfw());

        let mut source_map = HashMap::new();
        for s in &sources {
            source_map.insert(s.id().to_string(), s.clone());
        }

        Self {
            sources,
            source_map,
        }
    }

    /// Call when a source fails. If its site redirects elsewhere and the new address lists
    /// titles, saves that address and returns the rebuilt registry.
    pub async fn follow_move(
        &self,
        source_id: &str,
        client: &reqwest::Client,
        store: &zibra_core::AppSettingsStore,
        library: Option<Arc<zibra_core::LibraryStore>>,
    ) -> Option<Self> {
        let old = self.get(source_id)?.base_url().to_string();
        let landed = client.get(&old).send().await.ok()?.error_for_status().ok()?;
        let host = moved_host(&old, landed.url())?;
        if zibra_core::net::reaches_private(landed.url().as_str()).await {
            return None;
        }
        let mut settings = store.load();
        settings.custom_source_domains.insert(source_id.to_string(), host.clone());
        let registry = Self::new_with_client_settings_and_library(client.clone(), &settings, library);
        let source = registry.get(source_id)?;
        // Some sources use a fixed API and ignore custom addresses.
        if crate::catalog::host_key(source.base_url()) != crate::catalog::host_key(&format!("https://{host}")) {
            return None;
        }
        // Parked pages and invite links also redirect, but list nothing.
        if source.latest(1).await.ok()?.items.is_empty() {
            return None;
        }
        store
            .update(|s| {
                s.custom_source_domains.insert(source_id.to_string(), host);
            })
            .ok()?;
        Some(registry)
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Source>> {
        self.source_map.get(id).cloned()
    }

    pub fn all_sources(&self) -> &[Arc<dyn Source>] {
        &self.sources
    }

    pub fn ordered_catalog(
        &self,
        lang_filter: &str,
        search_query: &str,
        nsfw_enabled: bool,
    ) -> Vec<Arc<dyn Source>> {
        let nsfw_enabled = if cfg!(feature = "sfw-only") { false } else { nsfw_enabled };
        let q = search_query.trim().to_lowercase();
        let mut filtered: Vec<Arc<dyn Source>> = self
            .sources
            .iter()
            .filter(|s| {
                if !nsfw_enabled && s.is_nsfw() {
                    return false;
                }
                let match_lang = lang_filter == "ALL" || s.language().eq_ignore_ascii_case(lang_filter);
                let match_query = q.is_empty()
                    || s.name().to_lowercase().contains(&q)
                    || s.id().to_lowercase().contains(&q)
                    || s.tags().iter().any(|t| t.label().to_lowercase().contains(&q));
                match_lang && match_query
            })
            .cloned()
            .collect();

        filtered.sort_by_key(|a| a.priority_rank());
        filtered
    }

    pub async fn fetch_from_source(
        &self,
        source_id: &str,
        page: u32,
        latest: bool,
        query: Option<&str>,
        nsfw_enabled: bool,
    ) -> anyhow::Result<MangaPageResult> {
        let nsfw_enabled = if cfg!(feature = "sfw-only") { false } else { nsfw_enabled };
        let src = self
            .get(source_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown source {}", source_id))?;
        if !nsfw_enabled && src.is_nsfw() {
            anyhow::bail!("18+ NSFW source '{}' is hidden while Disable 18+ / NSFW is active.", src.name());
        }
        let mut res = if let Some(q) = query.filter(|s| !s.trim().is_empty()) {
            src.search(page, q).await
        } else if latest {
            src.latest(page).await
        } else {
            src.popular(page).await
        }?;
        if !nsfw_enabled {
            res.items.retain(|m| !m.is_nsfw());
        }
        Ok(res)
    }

    pub async fn search_global(
        &self,
        query: &str,
        pinned_ids: &HashSet<String>,
        nsfw_enabled: bool,
    ) -> Vec<zibra_core::Manga> {
        let nsfw_enabled = if cfg!(feature = "sfw-only") { false } else { nsfw_enabled };
        let q = query.trim().to_string();
        if q.is_empty() {
            return Vec::new();
        }
        let targets: Vec<Arc<dyn Source>> = if !pinned_ids.is_empty() {
            self.sources
                .iter()
                .filter(|s| (nsfw_enabled || !s.is_nsfw()) && pinned_ids.contains(s.id()))
                .take(24)
                .cloned()
                .collect()
        } else {
            self.sources
                .iter()
                .filter(|s| (nsfw_enabled || !s.is_nsfw()) && s.priority_rank() <= 12)
                .take(16)
                .cloned()
                .collect()
        };

        let mut handles = Vec::new();
        for src in targets {
            let q_clone = q.clone();
            handles.push(tokio::spawn(async move {
                match tokio::time::timeout(Duration::from_secs(7), src.search(1, &q_clone)).await {
                    Ok(Ok(res)) => res.items,
                    _ => Vec::new(),
                }
            }));
        }

        let mut combined = Vec::new();
        let mut seen = HashSet::new();
        for h in handles {
            if let Ok(items) = h.await {
                for m in items {
                    if !nsfw_enabled && m.is_nsfw() {
                        continue;
                    }
                    if seen.insert(m.id.clone()) {
                        combined.push(m);
                    }
                }
            }
        }
        combined
    }
}

/// The new host, if `landed` is an HTTPS address on a different site than `old`.
fn moved_host(old: &str, landed: &url::Url) -> Option<String> {
    let host = landed.host_str().filter(|_| landed.scheme() == "https")?;
    (crate::catalog::host_key(old) != crate::catalog::host_key(landed.as_str())).then(|| host.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_different_https_site_counts_as_a_move() {
        let moved = |to: &str| super::moved_host("https://mangalik.net", &url::Url::parse(to).unwrap());
        assert_eq!(moved("https://mangaleknet.com/").as_deref(), Some("mangaleknet.com"));
        assert_eq!(moved("https://www.mangalik.net/home"), None);
        assert_eq!(moved("http://mangaleknet.com/"), None);
    }
}

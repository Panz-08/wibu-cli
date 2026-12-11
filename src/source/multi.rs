//! Backend multi sumber.
//!
//! Sumber anime di Indonesia sering pindah domain atau tiba-tiba tidak punya
//! judul tertentu. Backend ini mencari di AnimeKu, Otakudesu, dan Samehadaku
//! sekaligus, lalu memilih sumber yang benar saat episode dibuka. Semua episode
//! tetap diurutkan dari nomor paling awal supaya daftar tidak melompat-lompat.

use async_trait::async_trait;

use crate::{
    models::{Episode, Listing, Meta, Movie, SearchMode, Stream},
    source::{animeku::Animeku, otakudesu::Otakudesu, samehadaku::Samehadaku, Source},
    util::normalize_episode_order,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Provider {
    Animeku,
    Otakudesu,
    Samehadaku,
}

impl Provider {
    fn id(self) -> &'static str {
        match self {
            Provider::Animeku => "animeku",
            Provider::Otakudesu => "otakudesu",
            Provider::Samehadaku => "samehadaku",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Provider::Animeku => "AnimeKu",
            Provider::Otakudesu => "Otakudesu",
            Provider::Samehadaku => "Samehadaku",
        }
    }

    fn from_hint(hint: Option<&str>) -> Option<Self> {
        match hint?.trim().to_lowercase().as_str() {
            "animeku" | "animeku.lol" | "aku" => Some(Provider::Animeku),
            "otakudesu" | "otaku" => Some(Provider::Otakudesu),
            "samehadaku" | "sameh" => Some(Provider::Samehadaku),
            _ => None,
        }
    }

    fn from_url(url: &str) -> Option<Self> {
        let url = url.to_lowercase();
        if url.contains("animeku") {
            Some(Provider::Animeku)
        } else if url.contains("otakudesu") {
            Some(Provider::Otakudesu)
        } else if url.contains("samehadaku") {
            Some(Provider::Samehadaku)
        } else {
            None
        }
    }

    fn detect(hint: Option<&str>, url: &str) -> Option<Self> {
        Self::from_hint(hint).or_else(|| Self::from_url(url))
    }
}

pub struct Multi {
    animeku: Animeku,
    otakudesu: Otakudesu,
    samehadaku: Samehadaku,
}

impl Multi {
    pub fn new() -> Self {
        Self {
            animeku: Animeku::new(),
            otakudesu: Otakudesu::new(),
            samehadaku: Samehadaku::new(),
        }
    }

    fn fallback_provider(hint: Option<&str>, url: &str) -> Provider {
        Provider::detect(hint, url).unwrap_or(Provider::Animeku)
    }

    async fn search_all(&mut self, query: &str, mode: SearchMode) -> anyhow::Result<Vec<Movie>> {
        let query = query.trim();
        if query.is_empty() || mode != SearchMode::All {
            let movies = self.animeku.search(query, mode).await?;
            return Ok(movies
                .into_iter()
                .map(|movie| tag_movie(movie, Provider::Animeku))
                .collect());
        }

        // Jalankan ketiga sumber bersamaan. Satu sumber mati tidak boleh
        // menggagalkan hasil dari sumber lain.
        let mut animeku_source = Animeku::new();
        let mut otakudesu_source = Otakudesu::new();
        let mut samehadaku_source = Samehadaku::new();
        let (animeku, otakudesu, samehadaku) = tokio::join!(
            animeku_source.search(query, mode),
            otakudesu_source.search(query, SearchMode::All),
            samehadaku_source.search(query, SearchMode::All),
        );

        let mut movies = vec![];
        let mut errors = vec![];
        let mut succeeded = 0usize;

        for (provider, result) in [
            (Provider::Animeku, animeku),
            (Provider::Otakudesu, otakudesu),
            (Provider::Samehadaku, samehadaku),
        ] {
            match result {
                Ok(items) => {
                    succeeded += 1;
                    movies.extend(items.into_iter().map(|movie| tag_movie(movie, provider)));
                }
                Err(error) => errors.push(format!("{}: {error:#}", provider.label())),
            }
        }

        if succeeded == 0 {
            anyhow::bail!("Semua sumber gagal.\n{}", errors.join("\n"));
        }

        for error in errors {
            crate::util::warn(format!("{error} (dilewati)"));
        }

        Ok(movies)
    }

    pub async fn listing(&mut self, url: &str) -> anyhow::Result<Listing> {
        match Provider::detect(None, url) {
            Some(Provider::Animeku) | None => Ok(tag_listing(
                self.animeku.listing(url).await?,
                Provider::Animeku,
            )),
            Some(provider) => anyhow::bail!(
                "Halaman berikutnya tidak tersedia untuk sumber {}.",
                provider.label()
            ),
        }
    }

    pub async fn search_listing(
        &mut self,
        query: Option<&str>,
        mode: SearchMode,
    ) -> anyhow::Result<Listing> {
        match query {
            Some(query) if mode == SearchMode::All => Ok(Listing {
                items: self.search_all(query, mode).await?,
                next: None,
            }),
            Some(query) => Ok(tag_listing(
                self.animeku.search_listing(query, mode).await?,
                Provider::Animeku,
            )),
            None => Ok(tag_listing(
                self.animeku.search_listing("", mode).await?,
                Provider::Animeku,
            )),
        }
    }
}

impl Default for Multi {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Source for Multi {
    fn name(&self) -> &'static str {
        "Multi sumber"
    }

    async fn search(&mut self, query: &str, mode: SearchMode) -> anyhow::Result<Vec<Movie>> {
        self.search_all(query, mode).await
    }

    async fn episodes(&self, movie: &Movie) -> anyhow::Result<(Vec<Episode>, Meta)> {
        let provider = Self::fallback_provider(movie.provider.as_deref(), &movie.id);

        let (mut episodes, meta) = match provider {
            Provider::Animeku => self.animeku.episodes(movie).await?,
            Provider::Otakudesu => self.otakudesu.episodes(movie).await?,
            Provider::Samehadaku => self.samehadaku.episodes(movie).await?,
        };

        for episode in &mut episodes {
            episode.provider = Some(provider.id().to_string());
        }

        // Jaring pengaman terakhir: urutkan ulang apa pun yang dikembalikan
        // sumber, termasuk kalau nomornya baru terbaca dari URL.
        normalize_episode_order(&mut episodes);

        Ok((episodes, meta))
    }

    async fn streams(&self, episode: &Episode) -> anyhow::Result<Vec<Stream>> {
        let provider = Self::fallback_provider(episode.provider.as_deref(), &episode.id);

        let mut streams = match provider {
            Provider::Animeku => self.animeku.streams(episode).await?,
            Provider::Otakudesu => self.otakudesu.streams(episode).await?,
            Provider::Samehadaku => self.samehadaku.streams(episode).await?,
        };

        for stream in &mut streams {
            stream.provider = Some(provider.id().to_string());
        }

        Ok(streams)
    }

    async fn resolve(&self, stream: &Stream) -> anyhow::Result<Option<String>> {
        let url = stream
            .url
            .as_deref()
            .or(stream.referer.as_deref())
            .unwrap_or_default();
        let provider = Self::fallback_provider(stream.provider.as_deref(), url);

        match provider {
            Provider::Animeku => self.animeku.resolve(stream).await,
            Provider::Otakudesu => self.otakudesu.resolve(stream).await,
            Provider::Samehadaku => self.samehadaku.resolve(stream).await,
        }
    }
}

fn tag_movie(mut movie: Movie, provider: Provider) -> Movie {
    movie.provider = Some(provider.id().to_string());
    movie.info = Some(match movie.info.take() {
        Some(info) if !info.trim().is_empty() => {
            format!("{} · {}", provider.label(), info.trim())
        }
        _ => provider.label().to_string(),
    });
    movie
}

fn tag_listing(mut listing: Listing, provider: Provider) -> Listing {
    listing.items = listing
        .items
        .into_iter()
        .map(|movie| tag_movie(movie, provider))
        .collect();
    listing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_provider_from_hint_or_url() {
        assert_eq!(
            Provider::detect(Some("otakudesu"), "https://contoh/"),
            Some(Provider::Otakudesu)
        );
        assert_eq!(
            Provider::detect(None, "https://samehadaku.today/series/x"),
            Some(Provider::Samehadaku)
        );
        assert_eq!(
            Provider::detect(None, "https://ww2.animeku.lol/x/"),
            Some(Provider::Animeku)
        );
    }

    #[test]
    fn tags_search_results_with_source() {
        let movie = Movie {
            title: "Contoh".to_string(),
            info: Some("Ongoing".to_string()),
            ..Default::default()
        };

        let tagged = tag_movie(movie, Provider::Samehadaku);
        assert_eq!(tagged.provider.as_deref(), Some("samehadaku"));
        assert_eq!(tagged.info.as_deref(), Some("Samehadaku · Ongoing"));
    }
}

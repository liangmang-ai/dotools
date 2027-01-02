use async_trait::async_trait;
use dotools_protocol::DomainResult;
use std::path::PathBuf;

#[cfg(windows)]
mod placeholders;
#[cfg(windows)]
pub use placeholders::is_cloud_placeholder;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformFileHit {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

/// Tier-2 asynchronous OS file search trait implemented per platform and fused by `dotools-search`.
#[async_trait]
pub trait PlatformSearch: Send + Sync {
    async fn search_files(&self, query: &str, limit: usize) -> DomainResult<Vec<PlatformFileHit>>;
}

#[derive(Debug, Default, Clone)]
pub struct NoopPlatformSearch;

#[async_trait]
impl PlatformSearch for NoopPlatformSearch {
    async fn search_files(
        &self,
        _query: &str,
        _limit: usize,
    ) -> DomainResult<Vec<PlatformFileHit>> {
        Ok(Vec::new())
    }
}

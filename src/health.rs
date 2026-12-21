use std::error::Error;

use thiserror::Error;

#[derive(Debug, Error)]
#[error("database health check failed")]
pub struct HealthCheckError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl HealthCheckError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

#[async_trait::async_trait]
pub(crate) trait HealthCheckStore: Send + Sync {
    async fn health_check(&self) -> Result<(), HealthCheckError>;
}

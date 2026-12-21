use super::Data;
use crate::health::{HealthCheckError, HealthCheckStore};

impl From<sqlx::Error> for HealthCheckError {
    fn from(source: sqlx::Error) -> Self {
        Self::new(source)
    }
}

#[async_trait::async_trait]
impl HealthCheckStore for Data {
    #[tracing::instrument(name = "data::health_check", level = "debug", skip_all)]
    async fn health_check(&self) -> Result<(), HealthCheckError> {
        sqlx::query_scalar::<_, i32>("SELECT 1")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }
}

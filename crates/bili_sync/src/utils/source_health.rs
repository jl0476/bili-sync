//! 视频源健康度：按源累计连续失败次数，达到阈值后熔断跳过该源，避免单个源持续失败
//! 反复拖慢整轮任务（例如某个 UP 空间接口稳定返回 403）。
//!
//! 规则：
//! - 每轮处理失败 → `consecutive_failures += 1`
//! - 处理成功 → 计数清零、解除熔断（源恢复后自动复活，无需人工干预）
//! - 计数达到 [`SUSPEND_THRESHOLD`] → `suspended = true`，后续轮次直接跳过
//! - 用户可在 Web UI 手动恢复（清除该源的记录）

use anyhow::{Context, Result};
use bili_sync_entity::video_source_health::{self, VideoSourceType};
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter};

/// 连续失败达到该次数后熔断该源。
///
/// 取值考量：默认下载间隔 20 分钟，5 次约等于 100 分钟。
/// 既不会因偶发网络抖动误熔断（需连续 5 轮失败），
/// 也不会让一个确定失效的源拖累太久（约 1.7 小时）。
pub const SUSPEND_THRESHOLD: i32 = 5;

/// 查询某个源是否已被熔断跳过
pub async fn is_suspended(
    connection: &DatabaseConnection,
    source_type: VideoSourceType,
    source_id: i32,
) -> Result<bool> {
    let record = video_source_health::Entity::find()
        .filter(video_source_health::Column::SourceType.eq(source_type))
        .filter(video_source_health::Column::SourceId.eq(source_id))
        .one(connection)
        .await
        .with_context(|| format!("查询视频源健康状态失败：{source_type:?}/{source_id}"))?;
    Ok(record.is_some_and(|r| r.suspended))
}

/// 记录一次失败：计数加一并更新最近错误，达到阈值时置为熔断
pub async fn record_failure(
    connection: &DatabaseConnection,
    source_type: VideoSourceType,
    source_id: i32,
    error: &str,
) -> Result<()> {
    let now = chrono::Utc::now().naive_utc();
    let existing = video_source_health::Entity::find()
        .filter(video_source_health::Column::SourceType.eq(source_type))
        .filter(video_source_health::Column::SourceId.eq(source_id))
        .one(connection)
        .await
        .with_context(|| format!("查询视频源健康状态失败：{source_type:?}/{source_id}"))?;
    match existing {
        Some(record) => {
            let failures = record.consecutive_failures.saturating_add(1);
            let suspended = failures >= SUSPEND_THRESHOLD;
            video_source_health::ActiveModel {
                id: Set(record.id),
                consecutive_failures: Set(failures),
                last_error: Set(Some(error.to_owned())),
                last_failed_at: Set(Some(now)),
                suspended: Set(suspended),
                updated_at: Set(now),
                ..Default::default()
            }
            .update(connection)
            .await
            .with_context(|| format!("更新视频源健康状态失败：{source_type:?}/{source_id}"))?;
        }
        None => {
            // 首次失败：阈值必然大于 1，因此首次不会立即熔断
            let suspended = SUSPEND_THRESHOLD <= 1;
            video_source_health::ActiveModel {
                source_type: Set(source_type),
                source_id: Set(source_id),
                consecutive_failures: Set(1),
                last_error: Set(Some(error.to_owned())),
                last_failed_at: Set(Some(now)),
                suspended: Set(suspended),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(connection)
            .await
            .with_context(|| format!("创建视频源健康状态失败：{source_type:?}/{source_id}"))?;
        }
    }
    Ok(())
}

/// 记录一次成功：清除连续失败计数并解除熔断
pub async fn record_success(
    connection: &DatabaseConnection,
    source_type: VideoSourceType,
    source_id: i32,
) -> Result<()> {
    let existing = video_source_health::Entity::find()
        .filter(video_source_health::Column::SourceType.eq(source_type))
        .filter(video_source_health::Column::SourceId.eq(source_id))
        .one(connection)
        .await
        .with_context(|| format!("查询视频源健康状态失败：{source_type:?}/{source_id}"))?;
    // 没有记录或本来就健康时无事可做，避免无谓写入
    let Some(record) = existing else {
        return Ok(());
    };
    if record.consecutive_failures == 0 && !record.suspended {
        return Ok(());
    }
    video_source_health::ActiveModel {
        id: Set(record.id),
        consecutive_failures: Set(0),
        suspended: Set(false),
        updated_at: Set(chrono::Utc::now().naive_utc()),
        ..Default::default()
    }
    .update(connection)
    .await
    .with_context(|| format!("重置视频源健康状态失败：{source_type:?}/{source_id}"))?;
    Ok(())
}

/// 手动解除某个源的熔断（供 Web UI 使用）
pub async fn clear_suspension(
    connection: &DatabaseConnection,
    source_type: VideoSourceType,
    source_id: i32,
) -> Result<u64> {
    Ok(video_source_health::Entity::delete_many()
        .filter(video_source_health::Column::SourceType.eq(source_type))
        .filter(video_source_health::Column::SourceId.eq(source_id))
        .exec(connection)
        .await
        .map_err(|e: DbErr| anyhow::anyhow!("清除视频源健康记录失败：{e}"))?
        .rows_affected)
}

#[cfg(test)]
mod tests {
    use bili_sync_migration::{Migrator, MigratorTrait};

    use super::*;

    async fn setup_test_db() -> (async_tempfile::TempDir, DatabaseConnection) {
        let dir = async_tempfile::TempDir::new().await.expect("create tempdir");
        let db_path = dir.dir_path().join("test.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.to_string_lossy());
        let conn = sea_orm::Database::connect(&url).await.expect("connect");
        Migrator::up(&conn, None).await.expect("migrate");
        (dir, conn)
    }

    /// 连续失败达到阈值后熔断，成功一次即恢复
    #[tokio::test]
    async fn suspend_after_threshold_and_recover_on_success() {
        let (_dir, conn) = setup_test_db().await;
        let (t, id) = (VideoSourceType::Submission, 7);
        // 首次失败不熔断
        record_failure(&conn, t, id, "err").await.expect("failure");
        assert!(!is_suspended(&conn, t, id).await.expect("query"));
        // 累计到阈值后熔断
        for _ in 1..SUSPEND_THRESHOLD {
            record_failure(&conn, t, id, "err").await.expect("failure");
        }
        assert!(is_suspended(&conn, t, id).await.expect("query"));
        // 一次成功即清零并解除熔断
        record_success(&conn, t, id).await.expect("success");
        assert!(!is_suspended(&conn, t, id).await.expect("query"));
    }

    /// 不同源之间互不影响
    #[tokio::test]
    async fn health_is_isolated_per_source() {
        let (_dir, conn) = setup_test_db().await;
        for _ in 0..SUSPEND_THRESHOLD {
            record_failure(&conn, VideoSourceType::Submission, 1, "err")
                .await
                .expect("failure");
        }
        assert!(
            is_suspended(&conn, VideoSourceType::Submission, 1)
                .await
                .expect("query")
        );
        // 同类型不同 id、不同类型同 id 都不受影响
        assert!(
            !is_suspended(&conn, VideoSourceType::Submission, 2)
                .await
                .expect("query")
        );
        assert!(!is_suspended(&conn, VideoSourceType::Favorite, 1).await.expect("query"));
    }
}

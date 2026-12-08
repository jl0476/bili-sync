use sea_orm_migration::prelude::*;

/// 创建 video_source_health 表：按视频源记录连续失败次数与最近错误，
/// 使单个源持续失败（如某 UP 空间接口稳定返回 403）时可以被自动熔断跳过，
/// 而不是每轮都失败一次并拖累整轮任务。
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(VideoSourceHealth::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(VideoSourceHealth::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(VideoSourceHealth::SourceType).text().not_null())
                    .col(ColumnDef::new(VideoSourceHealth::SourceId).integer().not_null())
                    .col(
                        ColumnDef::new(VideoSourceHealth::ConsecutiveFailures)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(ColumnDef::new(VideoSourceHealth::LastError).text().null())
                    .col(ColumnDef::new(VideoSourceHealth::LastFailedAt).timestamp().null())
                    .col(
                        ColumnDef::new(VideoSourceHealth::Suspended)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(ColumnDef::new(VideoSourceHealth::UpdatedAt).timestamp().not_null())
                    .to_owned(),
            )
            .await?;
        // (source_type, source_id) 唯一，用于按源 upsert
        manager
            .create_index(
                Index::create()
                    .name("idx_video_source_health_source")
                    .table(VideoSourceHealth::Table)
                    .col(VideoSourceHealth::SourceType)
                    .col(VideoSourceHealth::SourceId)
                    .unique()
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(VideoSourceHealth::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum VideoSourceHealth {
    Table,
    Id,
    SourceType,
    SourceId,
    ConsecutiveFailures,
    LastError,
    LastFailedAt,
    Suspended,
    UpdatedAt,
}

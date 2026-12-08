//! 视频源健康状态：按源记录连续失败次数与最近错误，用于单个源连续失败时自动熔断。
//!
//! 为什么不直接给 favorite/collection/submission/watch_later 各加字段：
//! 四个源表结构独立，逐表加字段会产生 4 份重复的实体与迁移逻辑，
//! 且熔断阈值、错误信息等属跨源通用的健康度概念，集中在一张表更易查询与清理。

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "video_source_health")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// 视频源类型：favorite / collection / submission / watch_later
    pub source_type: VideoSourceType,
    /// 对应源表中的主键 id
    pub source_id: i32,
    /// 连续失败次数；任一轮成功即清零
    pub consecutive_failures: i32,
    /// 最近一次失败的错误摘要
    pub last_error: Option<String>,
    /// 最近一次失败时间
    pub last_failed_at: Option<DateTime>,
    /// 是否已被熔断跳过（达到阈值后置 true，用户手动恢复或该源成功后清零）
    pub suspended: bool,
    pub updated_at: DateTime,
}

/// 视频源类型，与 [`crate::VideoSourceEnum`] 的四类源一一对应
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::N(16))")]
pub enum VideoSourceType {
    #[sea_orm(string_value = "favorite")]
    Favorite,
    #[sea_orm(string_value = "collection")]
    Collection,
    #[sea_orm(string_value = "submission")]
    Submission,
    #[sea_orm(string_value = "watch_later")]
    WatchLater,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

use thiserror::Error;

#[derive(Error, Debug, Clone)]
pub enum BiliError {
    #[error("response missing 'code' field, full response: {0}")]
    InvalidResponse(String),
    #[error("API returned error code {code}, full response: {response}")]
    ErrorResponse {
        code: i64,
        message: Option<String>,
        response: String,
    },
    #[error("risk control triggered by server, full response: {0}")]
    RiskControlOccurred(String),
    #[error("invalid HTTP response code {code} {reason} (host: {host})")]
    InvalidStatusCode {
        code: u16,
        reason: &'static str,
        host: String,
    },
    #[error("no video streams available (may indicate risk control)")]
    VideoStreamsEmpty,
}

impl BiliError {
    /// 是否为需要中断整轮任务的「全局」风控信号。
    ///
    /// 仅以下三类成立，它们的共同点是：继续请求只会加重问题或注定失败，
    /// 且与具体视频源无关（账号级/客户端级）：
    /// - `412`：明确的请求频率过高
    /// - `RiskControlOccurred`：服务端返回 `-352` 或要求 `v_voucher` 验证
    /// - `VideoStreamsEmpty`：播放地址整体缺失，通常是接口被降级
    ///
    /// **`403` 刻意不在此列。** 实测中 403 有两类来源，都是局部问题：
    /// 1. API 域（如 x/web-interface/card）：单个 UP 被封禁/空间受限/稿件权限不足
    /// 2. 音视频流 CDN：单个视频的某条流地址被拒绝，此时 `multi_fetch` 会继续尝试
    ///    backup_url，全部失败才算该视频失败
    ///
    /// 用 host 区分这两者并不可靠，线上实测音视频流的 host 并不限于 `bilivideo.*`，
    /// 还有 `zz*.yirujs.com`、`szbdys.com` 这类第三方 PCDN 域名，
    /// 按 host 白名单判断会把真正的 CDN 403 误判成 API 域 403。
    /// 这两类都不代表账号被限频，因此统一按「跳过当前源/当前视频」处理，
    /// 避免一个固定 403 的源反复终止整轮任务。
    pub fn is_risk_control_related(&self) -> bool {
        match self {
            BiliError::RiskControlOccurred(_) | BiliError::VideoStreamsEmpty => true,
            BiliError::InvalidStatusCode { code, .. } => *code == 412,
            _ => false,
        }
    }

    pub fn is_common_error(&self) -> bool {
        if let BiliError::ErrorResponse { code, message, .. } = self {
            for pair in [(-503, "服务暂不可用"), (-504, "服务调用超时")] {
                if *code == pair.0 && message.as_ref().is_some_and(|m| m == pair.1) {
                    return true;
                }
            }
        }
        false
    }

    /// 判断错误是否表示 UP 主账号不可用（封禁/注销/不存在/冻结）。
    /// 仅匹配 `ErrorResponse` 的 message 关键词，保守集合，可按上线后实测扩充。
    /// 不能用 code 判定：`-404` 既表示用户不存在也表示视频不存在（workflow.rs 中已用于视频）。
    ///
    /// 此函数是 [`is_upper_permanently_gone`] 与 [`is_upper_banned`] 的并集，保留以兼容旧调用点。
    #[allow(dead_code)]
    pub fn is_upper_unavailable(&self) -> bool {
        self.is_upper_permanently_gone() || self.is_upper_banned()
    }

    /// 判断错误是否表示 UP 主账号已永久不可恢复（注销/不存在）。
    /// 命中后应写入黑名单（Blacklist），不再参与任何巡检。
    pub fn is_upper_permanently_gone(&self) -> bool {
        if let BiliError::ErrorResponse { message, .. } = self
            && let Some(msg) = message
        {
            const KEYWORDS: &[&str] = &["该用户不存在", "用户不存在", "已注销"];
            return KEYWORDS.iter().any(|kw| msg.contains(kw));
        }
        false
    }

    /// 判断错误是否表示 UP 主账号被封禁/冻结（短期或永封无法区分）。
    /// 命中后应进入「封禁观察」状态（Banned），不进黑名单、不进恢复候选，
    /// 由用户人工判断是否转黑名单。
    pub fn is_upper_banned(&self) -> bool {
        if let BiliError::ErrorResponse { message, .. } = self
            && let Some(msg) = message
        {
            const KEYWORDS: &[&str] = &["账号已封禁", "账号被封禁", "已被冻结", "已被封禁", "空间已封禁"];
            return KEYWORDS.iter().any(|kw| msg.contains(kw));
        }
        false
    }

    /// 判断错误是否表示视频不可访问（不存在 / 稿件不可见），应标记为 invalid 跳过后续扫描。
    /// - `-404`：视频不存在（已删除）
    /// - `62002`：稿件不可见（UP 主设为私享 / 审核中 / 被删除等）
    pub fn is_video_inaccessible(&self) -> bool {
        if let BiliError::ErrorResponse { code, .. } = self {
            return *code == -404 || *code == 62002;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_upper_unavailable() {
        let make = |message: Option<&str>| BiliError::ErrorResponse {
            code: -404,
            message: message.map(String::from),
            response: String::new(),
        };
        // 命中关键词
        assert!(make(Some("该用户不存在")).is_upper_unavailable());
        assert!(make(Some("该账号已封禁")).is_upper_unavailable());
        assert!(make(Some("该账号已被冻结")).is_upper_unavailable());
        assert!(make(Some("空间已封禁")).is_upper_unavailable());
        // 不命中
        assert!(!make(Some("视频不存在")).is_upper_unavailable());
        assert!(!make(None).is_upper_unavailable());
        // 非 ErrorResponse 变体不应被判为 UP 不可用
        assert!(!BiliError::VideoStreamsEmpty.is_upper_unavailable());
        assert!(!BiliError::RiskControlOccurred("x".to_string()).is_upper_unavailable());
    }

    #[test]
    fn test_is_upper_permanently_gone_and_banned_split() {
        let make = |message: Option<&str>| BiliError::ErrorResponse {
            code: -404,
            message: message.map(String::from),
            response: String::new(),
        };
        // (message, 期望 permanently_gone, 期望 banned)
        // permanently_gone：注销/不存在
        let cases: &[(&str, bool, bool)] = &[
            ("该用户不存在", true, false),
            ("用户不存在", true, false),
            ("该 UP 已注销", true, false),
            // banned：封禁/冻结
            ("该账号已封禁", false, true),
            ("账号被封禁了", false, true),
            ("该账号已被冻结", false, true),
            ("已被封禁，请联系客服", false, true),
            ("空间已封禁", false, true),
            // 均不命中
            ("视频不存在", false, false),
            ("", false, false),
        ];
        for (msg, exp_gone, exp_banned) in cases {
            let e = make(Some(msg));
            assert_eq!(e.is_upper_permanently_gone(), *exp_gone, "msg={msg:?}");
            assert_eq!(e.is_upper_banned(), *exp_banned, "msg={msg:?}");
            // 并集应等于 is_upper_unavailable
            assert_eq!(e.is_upper_unavailable(), *exp_gone || *exp_banned, "msg={msg:?}");
        }
        // None 与非 ErrorResponse 变体：三个函数都应为 false
        assert!(!make(None).is_upper_permanently_gone());
        assert!(!make(None).is_upper_banned());
        assert!(!BiliError::VideoStreamsEmpty.is_upper_permanently_gone());
        assert!(!BiliError::VideoStreamsEmpty.is_upper_banned());
    }

    #[test]
    fn test_is_video_inaccessible() {
        let make = |code: i64| BiliError::ErrorResponse {
            code,
            message: Some("test".to_string()),
            response: String::new(),
        };
        // 不存在 / 不可见 → 应标记 invalid
        assert!(make(-404).is_video_inaccessible());
        assert!(make(62002).is_video_inaccessible());
        // 其他错误码不应标记 invalid
        assert!(!make(-509).is_video_inaccessible()); // 限频
        assert!(!make(-352).is_video_inaccessible()); // 风控
        assert!(!make(0).is_video_inaccessible());
        // 非 ErrorResponse 变体
        assert!(!BiliError::VideoStreamsEmpty.is_video_inaccessible());
        assert!(!BiliError::RiskControlOccurred("x".to_string()).is_video_inaccessible());
    }

    /// 风控判定：只有 412 / -352 / 流为空会中断整轮，403 一律按局部失败处理。
    ///
    /// 403 的实际来源已在线上日志中确认有两类，且都是局部问题：
    /// - 单个 UP 的 API 请求（如 card 接口）
    /// - 单个视频的音视频流 CDN（`failed to download file from all 1 urls`）
    ///
    /// 这两者都不代表账号被限频，若中断整轮会让其他视频源长期饥饿。
    #[test]
    fn test_is_risk_control_related() {
        let make = |code: u16, host: &str| BiliError::InvalidStatusCode {
            code,
            reason: "test",
            host: host.to_string(),
        };
        // 412 限频：中断整轮
        assert!(make(412, "api.bilibili.com").is_risk_control_related());
        assert!(make(412, "upos-sz-mirrorcos.bilivideo.com").is_risk_control_related());
        // 403：无论 API 域还是 CDN 域，都不中断整轮
        assert!(!make(403, "api.bilibili.com").is_risk_control_related());
        assert!(!make(403, "upos-sz-mirrorcos.bilivideo.com").is_risk_control_related());
        assert!(!make(403, "xy116x207x155x163xy240ey95dy1010y700yy8dxy.mcdn.bilivideo.cn").is_risk_control_related());
        // 其它状态码不属于风控
        assert!(!make(500, "api.bilibili.com").is_risk_control_related());
        // 明确的风控响应与流为空仍中断整轮
        assert!(BiliError::RiskControlOccurred("v_voucher".to_string()).is_risk_control_related());
        assert!(BiliError::VideoStreamsEmpty.is_risk_control_related());
        // 普通业务错误不中断整轮
        assert!(!BiliError::VideoStreamsEmpty.is_video_inaccessible());
        assert!(!BiliError::InvalidResponse("x".to_string()).is_risk_control_related());
    }
}

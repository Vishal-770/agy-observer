use std::collections::HashMap;
use std::time::Duration;

use agy_core::{
    ModelRegistryEntry, QuotaSnapshotRecord, SourceKind, classify_billing_channel,
    is_valid_model_slug, parse_model_enum_str,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::discovery::LsEndpoint;

#[derive(Debug, Clone)]
pub struct UserStatusSummary {
    pub tier_id: Option<String>,
    pub tier_name: Option<String>,
    pub tier_multiplier: Option<String>,
    pub legacy_plan_name: Option<String>,
    pub available_prompt_credits: Option<i64>,
    pub used_prompt_credits: Option<i64>,
    pub available_flow_credits: Option<i64>,
    pub used_flow_credits: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct QuotaSummaryResult {
    pub snapshots: Vec<QuotaSnapshotRecord>,
    /// True when Workspace/Enterprise/PAYG returns empty `groups: []` (NOT exhausted!).
    pub is_empty_groups: bool,
    pub description: Option<String>,
}

pub struct LsClient {
    endpoint: LsEndpoint,
    http: Client,
}

impl LsClient {
    pub fn new(endpoint: LsEndpoint) -> Result<Self> {
        let http = Client::builder()
            .danger_accept_invalid_certs(true) // strictly scoped to loopback LS self-signed certs
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .no_proxy()
            .build()
            .context("failed to build loopback HTTP client")?;
        Ok(Self { endpoint, http })
    }

    pub fn endpoint(&self) -> &LsEndpoint {
        &self.endpoint
    }

    /// Probes all candidate endpoints and returns the first live responding client.
    pub fn connect_first_alive(endpoints: &[LsEndpoint]) -> Option<Self> {
        for ep in endpoints {
            if let Ok(client) = Self::new(ep.clone())
                && client.probe_alive()
            {
                return Some(client);
            }
        }
        None
    }

    fn rpc_post<Req: Serialize, Resp: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        body: &Req,
    ) -> Result<Resp> {
        let url = format!(
            "{}/exa.language_server_pb.LanguageServerService/{method}",
            self.endpoint.base_url()
        );
        let resp = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Connect-Protocol-Version", "1")
            .header("X-Codeium-Csrf-Token", self.endpoint.csrf_token.expose())
            .header(
                "x-antigravity-csrf-token",
                self.endpoint.csrf_token.expose(),
            )
            .header("Accept-Encoding", "identity")
            .json(body)
            .send()
            .with_context(|| {
                format!(
                    "LS RPC {method} failed at {}",
                    self.endpoint.redacted_label()
                )
            })?;

        let status = resp.status();
        if !status.is_success() {
            anyhow::bail!("LS RPC {method} returned HTTP {status}");
        }
        resp.json::<Resp>()
            .with_context(|| format!("failed to decode LS RPC {method} JSON"))
    }

    pub fn probe_alive(&self) -> bool {
        let body = serde_json::json!({});
        let url = format!(
            "{}/exa.language_server_pb.LanguageServerService/GetUserStatus",
            self.endpoint.base_url()
        );
        self.http
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Connect-Protocol-Version", "1")
            .header("X-Codeium-Csrf-Token", self.endpoint.csrf_token.expose())
            .header(
                "x-antigravity-csrf-token",
                self.endpoint.csrf_token.expose(),
            )
            .header("Accept-Encoding", "identity")
            .json(&body)
            .send()
            .is_ok_and(|r| r.status().is_success())
    }

    /// Calls `GetUserStatus`, preferring `userStatus.userTier.name` over legacy `planInfo.planName`.
    pub fn get_user_status(&self) -> Result<UserStatusSummary> {
        let resp: GetUserStatusResp = self.rpc_post("GetUserStatus", &serde_json::json!({}))?;
        let us = resp.user_status.unwrap_or_default();
        let ut = us.user_tier.unwrap_or_default();
        let ps = us.plan_status.unwrap_or_default();
        let legacy_plan_name = ps.plan_info.and_then(|p| p.plan_name);
        let tier_multiplier = detect_ultra_multiplier(
            ut.id.as_deref(),
            ut.name.as_deref(),
            ut.description.as_deref(),
        );

        Ok(UserStatusSummary {
            tier_id: ut.id,
            tier_name: ut.name.or_else(|| legacy_plan_name.clone()),
            tier_multiplier,
            legacy_plan_name,
            available_prompt_credits: ps.available_prompt_credits,
            used_prompt_credits: ps.used_prompt_credits,
            available_flow_credits: ps.available_flow_credits,
            used_flow_credits: ps.used_flow_credits,
        })
    }

    /// Calls `RetrieveUserQuotaSummary`, preserving `disabled: true`, applying the proto3
    /// zero-omission rule, and flagging empty `groups: []` (Workspace/PAYG/Enterprise).
    pub fn retrieve_user_quota_summary(
        &self,
        account_label: &str,
        tier_name: Option<&str>,
        tier_multiplier: Option<&str>,
        force_refresh: bool,
    ) -> Result<QuotaSummaryResult> {
        let body = if force_refresh {
            serde_json::json!({ "forceRefresh": true })
        } else {
            serde_json::json!({})
        };
        let outer: RetrieveQuotaResp = self.rpc_post("RetrieveUserQuotaSummary", &body)?;
        let inner = outer.response.unwrap_or_default();
        let now_ms = Utc::now().timestamp_millis();

        if inner.groups.is_empty() {
            return Ok(QuotaSummaryResult {
                snapshots: Vec::new(),
                is_empty_groups: true,
                description: inner.description,
            });
        }

        let mut snapshots = Vec::new();
        for g in inner.groups {
            let group_name = g
                .display_name
                .unwrap_or_else(|| "Unnamed Group".to_string());
            for b in g.buckets {
                let bucket_id = b.bucket_id.unwrap_or_default();
                if bucket_id.is_empty() {
                    continue;
                }
                let reset_ms = b.reset_time.as_deref().and_then(parse_valid_reset_ms);
                let window_label = b
                    .window
                    .filter(|w| !w.trim().is_empty())
                    .unwrap_or_else(|| infer_window_label(reset_ms, now_ms));

                // Proto3 zero-omission rule: if `remainingFraction` is absent AND `!disabled`
                // AND `resetTime > now`, the bucket is 0% remaining (exhausted), NOT 100%!
                let remaining_fraction = if b.disabled {
                    Some(b.remaining_fraction.unwrap_or(1.0).clamp(0.0, 1.0))
                } else if let Some(rf) = b.remaining_fraction {
                    rf.is_finite().then_some(rf.clamp(0.0, 1.0))
                } else if reset_ms.is_some_and(|r| r > now_ms) {
                    Some(0.0)
                } else {
                    None
                };

                snapshots.push(QuotaSnapshotRecord {
                    account_label: account_label.to_string(),
                    timestamp_ms: now_ms,
                    group_name: group_name.clone(),
                    bucket_id,
                    window_label,
                    remaining_fraction,
                    reset_time_ms: reset_ms,
                    disabled: b.disabled,
                    tier_name: tier_name.map(str::to_string),
                    tier_multiplier: tier_multiplier.map(str::to_string),
                    source_kind: SourceKind::Rpc,
                });
            }
        }

        Ok(QuotaSummaryResult {
            snapshots,
            is_empty_groups: false,
            description: inner.description,
        })
    }

    /// Calls `GetAvailableModels` for zero-hardcoding model IDs, enums, context limits,
    /// display labels, and deprecated-model reroutes.
    pub fn get_available_models(&self, force_refresh: bool) -> Result<Vec<ModelRegistryEntry>> {
        let body = serde_json::json!({ "forceRefresh": force_refresh });
        let outer: GetAvailableModelsResp = self.rpc_post("GetAvailableModels", &body)?;
        let inner = outer.response.unwrap_or_default();
        let now_ms = Utc::now().timestamp_millis();

        let mut out = Vec::new();
        for (model_id, details) in inner.models {
            if !is_valid_model_slug(&model_id) {
                continue;
            }
            let enum_id = details
                .model
                .as_deref()
                .and_then(parse_model_enum_str)
                .or(details.model_enum_num);
            let deprecated_by = inner
                .deprecated_model_ids
                .get(&model_id)
                .and_then(|d| d.new_model_id.clone());

            out.push(ModelRegistryEntry {
                model_key: model_id.clone(),
                enum_id,
                raw_id: Some(model_id.clone()),
                display_name: details.display_name.clone(),
                provider: details.model_provider,
                billing_channel: classify_billing_channel(
                    &model_id,
                    details.display_name.as_deref(),
                    details.pricing_type.as_deref(),
                ),
                max_tokens: details.max_tokens,
                max_output_tokens: details.max_output_tokens,
                pricing_type: details.pricing_type,
                deprecated_by,
                source_kind: SourceKind::Rpc,
                last_seen_at: now_ms,
            });
        }
        Ok(out)
    }

    /// Fallback dynamic model catalog via `GetCascadeModelConfigs`.
    pub fn get_cascade_model_configs(&self) -> Result<Vec<ModelRegistryEntry>> {
        let resp: GetCascadeModelConfigsResp =
            self.rpc_post("GetCascadeModelConfigs", &serde_json::json!({}))?;
        let now_ms = Utc::now().timestamp_millis();
        let mut out = Vec::new();
        for cfg in resp.client_model_configs {
            let model_id = match cfg.model_id.filter(|s| is_valid_model_slug(s)) {
                Some(id) => id,
                None => continue,
            };
            let enum_id = cfg
                .model_or_alias
                .and_then(|moa| moa.model)
                .as_deref()
                .and_then(parse_model_enum_str);

            out.push(ModelRegistryEntry {
                model_key: model_id.clone(),
                enum_id,
                raw_id: Some(model_id.clone()),
                display_name: cfg.label.clone(),
                provider: cfg.provider,
                billing_channel: classify_billing_channel(
                    &model_id,
                    cfg.label.as_deref(),
                    cfg.pricing_type.as_deref(),
                ),
                max_tokens: None,
                max_output_tokens: None,
                pricing_type: cfg.pricing_type,
                deprecated_by: None,
                source_kind: SourceKind::Rpc,
                last_seen_at: now_ms,
            });
        }
        Ok(out)
    }

    /// Fetches the live context window breakdown (`tokenBreakdown.groups[]`) and
    /// turn-by-turn context growth series for `cascade_id` via
    /// `GetCascadeTrajectoryGeneratorMetadata` (with `includeMessages: false`).
    pub fn get_context_breakdown(&self, cascade_id: &str) -> Result<Option<ContextBreakdown>> {
        let (ctx, _) = self.get_context_and_turn_usage(cascade_id)?;
        Ok(ctx)
    }

    /// Fetches both the live context window breakdown and per-turn observed token usage
    /// in a single `GetCascadeTrajectoryGeneratorMetadata` call. Useful for recovering exact
    /// token counts on legacy `.pb` conversations that have no local SQLite `UsageMetadata`.
    pub fn get_context_and_turn_usage(
        &self,
        cascade_id: &str,
    ) -> Result<(Option<ContextBreakdown>, Vec<TurnUsageSample>)> {
        let body = serde_json::json!({
            "cascadeId": cascade_id,
            "generatorMetadataOffset": 0,
            "includeMessages": false,
        });
        let resp: GetGeneratorMetadataResp =
            self.rpc_post("GetCascadeTrajectoryGeneratorMetadata", &body)?;

        struct LatestBreakdown {
            max_context_tokens: Option<u64>,
            estimated_tokens_used: Option<u64>,
            truncation_reason: Option<String>,
            tb: TokenBreakdownDto,
        }

        let mut growth: Vec<ContextGrowthPoint> = Vec::new();
        let mut latest_tb: Option<LatestBreakdown> = None;
        let mut turn_usage: Vec<TurnUsageSample> = Vec::new();

        for (idx, gm) in resp.generator_metadata.into_iter().enumerate() {
            let step_index = gm.step_indices.first().copied().unwrap_or(idx as i64);
            let Some(cm) = gm.chat_model else {
                continue;
            };

            if let Some(u) = cm.usage {
                let model_raw = cm
                    .response_model
                    .filter(|s| !s.trim().is_empty())
                    .or(u.model)
                    .or(cm.model)
                    .filter(|s| !s.trim().is_empty());
                turn_usage.push(TurnUsageSample {
                    step_index,
                    model_raw,
                    input_tokens: u.input_tokens,
                    cache_read_tokens: u.cache_read_tokens,
                    output_tokens: u.output_tokens,
                    thinking_tokens: u.thinking_output_tokens,
                    candidate_tokens: u.response_output_tokens,
                });
            }

            let Some(cwm) = cm
                .chat_start_metadata
                .and_then(|csm| csm.context_window_metadata)
            else {
                continue;
            };
            let est = cwm.estimated_tokens_used.unwrap_or(0).max(0) as u64;
            let max_c = cwm.max_context_tokens.unwrap_or(0).max(0) as u64;
            let tb_total = cwm
                .token_breakdown
                .as_ref()
                .and_then(|t| t.total_tokens)
                .unwrap_or(0)
                .max(0) as u64;
            let used = if tb_total > 0 { tb_total } else { est };
            if used > 0 {
                growth.push(ContextGrowthPoint {
                    gen_index: idx as u64,
                    total_tokens: used,
                    max_tokens: (max_c > 0).then_some(max_c),
                });
            }
            if let Some(tb) = cwm.token_breakdown {
                latest_tb = Some(LatestBreakdown {
                    max_context_tokens: (max_c > 0).then_some(max_c),
                    estimated_tokens_used: (est > 0).then_some(est),
                    truncation_reason: cwm.truncation_reason,
                    tb,
                });
            }
        }

        let Some(LatestBreakdown {
            max_context_tokens,
            estimated_tokens_used,
            truncation_reason,
            tb,
        }) = latest_tb
        else {
            return Ok((None, turn_usage));
        };

        let mut groups: Vec<ContextGroup> = tb
            .groups
            .into_iter()
            .map(|g| {
                let mut children: Vec<ContextChild> = g
                    .children
                    .into_iter()
                    .map(|c| ContextChild {
                        name: c.name.unwrap_or_default(),
                        tokens: c.num_tokens.unwrap_or(0).max(0) as u64,
                    })
                    .collect();
                children.sort_by_key(|c| std::cmp::Reverse(c.tokens));
                ContextGroup {
                    name: g.name.unwrap_or_default(),
                    group_type: g.group_type.unwrap_or_default(),
                    tokens: g.num_tokens.unwrap_or(0).max(0) as u64,
                    children,
                }
            })
            .collect();
        groups.sort_by_key(|g| std::cmp::Reverse(g.tokens));

        let total_tokens = tb
            .total_tokens
            .map(|v| v.max(0) as u64)
            .filter(|&v| v > 0)
            .unwrap_or_else(|| groups.iter().map(|g| g.tokens).sum());

        // Downsample growth curve gently if very long (> 120 points) to keep payloads crisp.
        if growth.len() > 120 {
            let step = growth.len().div_ceil(120);
            let mut sampled: Vec<ContextGrowthPoint> =
                growth.iter().step_by(step).cloned().collect();
            if let Some(last) = growth.last()
                && sampled.last().map(|p| p.gen_index) != Some(last.gen_index)
            {
                sampled.push(last.clone());
            }
            growth = sampled;
        }

        Ok((
            Some(ContextBreakdown {
                cascade_id: cascade_id.to_string(),
                total_tokens,
                max_context_tokens,
                estimated_tokens_used,
                truncation_reason,
                groups,
                growth,
            }),
            turn_usage,
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextChild {
    pub name: String,
    pub tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextGroup {
    pub name: String,
    pub group_type: String,
    pub tokens: u64,
    pub children: Vec<ContextChild>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextGrowthPoint {
    pub gen_index: u64,
    pub total_tokens: u64,
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextBreakdown {
    pub cascade_id: String,
    pub total_tokens: u64,
    pub max_context_tokens: Option<u64>,
    pub estimated_tokens_used: Option<u64>,
    pub truncation_reason: Option<String>,
    pub groups: Vec<ContextGroup>,
    pub growth: Vec<ContextGrowthPoint>,
}

#[derive(Debug, Default, Deserialize)]
struct GetGeneratorMetadataResp {
    #[serde(default, rename = "generatorMetadata")]
    generator_metadata: Vec<GeneratorMetadataDto>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TurnUsageSample {
    pub step_index: i64,
    pub model_raw: Option<String>,
    pub input_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub thinking_tokens: Option<i64>,
    pub candidate_tokens: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct GeneratorMetadataDto {
    #[serde(default, rename = "chatModel")]
    chat_model: Option<ChatModelDto>,
    #[serde(default, rename = "stepIndices")]
    step_indices: Vec<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct ChatModelDto {
    #[serde(default, rename = "chatStartMetadata")]
    chat_start_metadata: Option<ChatStartMetadataDto>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, rename = "responseModel")]
    response_model: Option<String>,
    #[serde(default)]
    usage: Option<UsageDto>,
}

#[derive(Debug, Default, Deserialize)]
struct UsageDto {
    #[serde(default)]
    model: Option<String>,
    #[serde(
        default,
        rename = "inputTokens",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    input_tokens: Option<i64>,
    #[serde(
        default,
        rename = "cacheReadTokens",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    cache_read_tokens: Option<i64>,
    #[serde(
        default,
        rename = "outputTokens",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    output_tokens: Option<i64>,
    #[serde(
        default,
        rename = "thinkingOutputTokens",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    thinking_output_tokens: Option<i64>,
    #[serde(
        default,
        rename = "responseOutputTokens",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    response_output_tokens: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct ChatStartMetadataDto {
    #[serde(default, rename = "contextWindowMetadata")]
    context_window_metadata: Option<ContextWindowMetadataDto>,
}

#[derive(Debug, Default, Deserialize)]
struct ContextWindowMetadataDto {
    #[serde(
        default,
        rename = "maxContextTokens",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    max_context_tokens: Option<i64>,
    #[serde(
        default,
        rename = "estimatedTokensUsed",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    estimated_tokens_used: Option<i64>,
    #[serde(default, rename = "truncationReason")]
    truncation_reason: Option<String>,
    #[serde(default, rename = "tokenBreakdown")]
    token_breakdown: Option<TokenBreakdownDto>,
}

#[derive(Debug, Default, Deserialize)]
struct TokenBreakdownDto {
    #[serde(
        default,
        rename = "totalTokens",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    total_tokens: Option<i64>,
    #[serde(default)]
    groups: Vec<TokenBreakdownGroupDto>,
}

#[derive(Debug, Default, Deserialize)]
struct TokenBreakdownGroupDto {
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "type")]
    group_type: Option<String>,
    #[serde(
        default,
        rename = "numTokens",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    num_tokens: Option<i64>,
    #[serde(default)]
    children: Vec<TokenBreakdownChildDto>,
}

#[derive(Debug, Default, Deserialize)]
struct TokenBreakdownChildDto {
    #[serde(default)]
    name: Option<String>,
    #[serde(
        default,
        rename = "numTokens",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    num_tokens: Option<i64>,
}

/// Extracts `5x` or `20x` Ultra tier multiplier dynamically from tier metadata.
pub fn detect_ultra_multiplier(
    id: Option<&str>,
    name: Option<&str>,
    description: Option<&str>,
) -> Option<String> {
    let combined = format!(
        "{} {} {}",
        id.unwrap_or(""),
        name.unwrap_or(""),
        description.unwrap_or("")
    )
    .to_ascii_lowercase();

    if combined.contains("ultra-lite")
        || combined.contains("ultra_lite")
        || has_word_token(&combined, "5x")
    {
        return Some("5x".to_string());
    }
    if has_word_token(&combined, "20x") {
        return Some("20x".to_string());
    }
    if let Some(tid) = id.map(|s| s.to_ascii_lowercase())
        && (tid == "g1-ultra-tier" || (tid.starts_with("g1-ultra-") && tid.ends_with("-tier")))
        && !tid.contains("lite")
        && !tid.contains("5x")
    {
        return Some("20x".to_string());
    }
    None
}

fn has_word_token(text: &str, needle: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == needle)
}

pub fn parse_valid_reset_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with("0001-01-01") {
        return None;
    }
    let dt = DateTime::parse_from_rfc3339(s).ok()?;
    let sec = dt.timestamp();
    // Valid window: year 2000 .. year 2100.
    if !(946_684_800..=4_102_444_800).contains(&sec) {
        return None;
    }
    Some(dt.timestamp_millis())
}

fn infer_window_label(reset_ms: Option<i64>, now_ms: i64) -> String {
    if let Some(r) = reset_ms
        && r <= now_ms + 6 * 3_600_000
    {
        return "5h".to_string();
    }
    "weekly".to_string()
}

/// Custom visitor allowing proto3 JSON integer fields serialized as either string or number.
fn deserialize_opt_i64_str_or_num<'de, D: Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<i64>, D::Error> {
    struct V;
    impl Visitor<'_> for V {
        type Value = Option<i64>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("optional integer or numeric string")
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
            Ok(Some(v))
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
            Ok(i64::try_from(v).ok())
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
            Ok(v.trim().parse::<i64>().ok())
        }
    }
    de.deserialize_any(V)
}

#[derive(Debug, Default, Deserialize)]
struct GetUserStatusResp {
    #[serde(default, rename = "userStatus")]
    user_status: Option<UserStatusDto>,
}

#[derive(Debug, Default, Deserialize)]
struct UserStatusDto {
    #[serde(default, rename = "userTier")]
    user_tier: Option<UserTierDto>,
    #[serde(default, rename = "planStatus")]
    plan_status: Option<PlanStatusDto>,
}

#[derive(Debug, Default, Deserialize)]
struct UserTierDto {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct PlanStatusDto {
    #[serde(default, rename = "planInfo")]
    plan_info: Option<PlanInfoDto>,
    #[serde(
        default,
        rename = "availablePromptCredits",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    available_prompt_credits: Option<i64>,
    #[serde(
        default,
        rename = "usedPromptCredits",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    used_prompt_credits: Option<i64>,
    #[serde(
        default,
        rename = "availableFlowCredits",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    available_flow_credits: Option<i64>,
    #[serde(
        default,
        rename = "usedFlowCredits",
        deserialize_with = "deserialize_opt_i64_str_or_num"
    )]
    used_flow_credits: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct PlanInfoDto {
    #[serde(default, rename = "planName")]
    plan_name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RetrieveQuotaResp {
    #[serde(default)]
    response: Option<QuotaInnerDto>,
}

#[derive(Debug, Default, Deserialize)]
struct QuotaInnerDto {
    #[serde(default)]
    groups: Vec<QuotaGroupDto>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct QuotaGroupDto {
    #[serde(default, rename = "displayName")]
    display_name: Option<String>,
    #[serde(default)]
    buckets: Vec<QuotaBucketDto>,
}

#[derive(Debug, Default, Deserialize)]
struct QuotaBucketDto {
    #[serde(default, rename = "bucketId")]
    bucket_id: Option<String>,
    #[serde(default)]
    window: Option<String>,
    #[serde(default, rename = "remainingFraction")]
    remaining_fraction: Option<f64>,
    #[serde(default, rename = "resetTime")]
    reset_time: Option<String>,
    #[serde(default)]
    disabled: bool,
}

#[derive(Debug, Default, Deserialize)]
struct GetAvailableModelsResp {
    #[serde(default)]
    response: Option<AvailableModelsInnerDto>,
}

#[derive(Debug, Default, Deserialize)]
struct AvailableModelsInnerDto {
    #[serde(default)]
    models: HashMap<String, ModelDetailsDto>,
    #[serde(default, rename = "deprecatedModelIds")]
    deprecated_model_ids: HashMap<String, DeprecatedRerouteDto>,
}

#[derive(Debug, Default, Deserialize)]
struct ModelDetailsDto {
    #[serde(default, rename = "displayName")]
    display_name: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, rename = "modelEnum")]
    model_enum_num: Option<u64>,
    #[serde(default, rename = "maxTokens")]
    max_tokens: Option<i64>,
    #[serde(default, rename = "maxOutputTokens")]
    max_output_tokens: Option<i64>,
    #[serde(default, rename = "modelProvider")]
    model_provider: Option<String>,
    #[serde(default, rename = "pricingType")]
    pricing_type: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct DeprecatedRerouteDto {
    #[serde(default, rename = "newModelId")]
    new_model_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct GetCascadeModelConfigsResp {
    #[serde(default, rename = "clientModelConfigs")]
    client_model_configs: Vec<ClientModelConfigDto>,
}

#[derive(Debug, Default, Deserialize)]
struct ClientModelConfigDto {
    #[serde(default)]
    label: Option<String>,
    #[serde(default, rename = "modelId")]
    model_id: Option<String>,
    #[serde(default, rename = "modelOrAlias")]
    model_or_alias: Option<ModelOrAliasDto>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default, rename = "pricingType")]
    pricing_type: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ModelOrAliasDto {
    #[serde(default)]
    model: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::SecretToken;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn spawn_mock_ls(routes: Vec<(&'static str, &'static str)>) -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for stream in listener.incoming().take(routes.len()) {
                let mut s = stream.unwrap();
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = routes
                    .iter()
                    .find(|(path, _)| req.contains(*path))
                    .map(|(_, b)| *b)
                    .unwrap_or("{}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        (port, handle)
    }

    #[test]
    fn mock_ls_user_status_quota_and_available_models() {
        let future_reset = (Utc::now() + chrono::Duration::hours(3)).to_rfc3339();
        let quota_body: &'static str = Box::leak(
            format!(
                r#"{{
                    "response": {{
                        "groups": [
                            {{
                                "displayName": "Gemini 9 Nebula",
                                "buckets": [
                                    {{ "bucketId": "nebula-5h", "window": "5h", "resetTime": "{future_reset}" }},
                                    {{ "bucketId": "nebula-weekly", "window": "weekly", "remainingFraction": 1.0, "disabled": true }}
                                ]
                            }}
                        ]
                    }}
                }}"#
            )
            .into_boxed_str(),
        );

        let (port, handle) = spawn_mock_ls(vec![
            (
                "/GetUserStatus",
                r#"{
                    "userStatus": {
                        "userTier": { "id": "g1-ultra-tier", "name": "Google AI Ultra" },
                        "planStatus": {
                            "planInfo": { "planName": "Pro" },
                            "availablePromptCredits": "500"
                        }
                    }
                }"#,
            ),
            ("/RetrieveUserQuotaSummary", quota_body),
            (
                "/GetAvailableModels",
                r#"{
                    "response": {
                        "models": {
                            "gemini-9-nebula": {
                                "displayName": "Gemini 9 Nebula",
                                "model": "MODEL_PLACEHOLDER_M888",
                                "maxTokens": 1048576,
                                "maxOutputTokens": 65536,
                                "modelProvider": "GOOGLE"
                            }
                        },
                        "deprecatedModelIds": {
                            "gemini-old": { "newModelId": "gemini-9-nebula" }
                        }
                    }
                }"#,
            ),
        ]);

        let client = LsClient::new(LsEndpoint {
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port,
            csrf_token: SecretToken::new("test-csrf"),
            ls_version: Some("2.43.0".into()),
            source: "mock",
        })
        .unwrap();

        let status = client.get_user_status().unwrap();
        // MUST prefer userTier.name over legacy planInfo.planName!
        assert_eq!(status.tier_name.as_deref(), Some("Google AI Ultra"));
        assert_eq!(status.tier_multiplier.as_deref(), Some("20x"));
        assert_eq!(status.available_prompt_credits, Some(500));

        let quota = client
            .retrieve_user_quota_summary(
                "host",
                status.tier_name.as_deref(),
                status.tier_multiplier.as_deref(),
                false,
            )
            .unwrap();
        assert!(!quota.is_empty_groups);
        assert_eq!(quota.snapshots.len(), 2);
        // Proto3 omitted remainingFraction + future reset -> 0.0 (exhausted)!
        assert_eq!(quota.snapshots[0].remaining_fraction, Some(0.0));
        // Disabled bucket preserved!
        assert!(quota.snapshots[1].disabled);

        let models = client.get_available_models(false).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].model_key, "gemini-9-nebula");
        assert_eq!(models[0].enum_id, Some(888));
        assert_eq!(models[0].max_tokens, Some(1_048_576));

        handle.join().unwrap();
    }

    #[test]
    fn empty_groups_flagged_as_not_exhausted() {
        let (port, handle) = spawn_mock_ls(vec![(
            "/RetrieveUserQuotaSummary",
            r#"{"response":{"groups":[],"description":"Enterprise plan"}}"#,
        )]);
        let client = LsClient::new(LsEndpoint {
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port,
            csrf_token: SecretToken::new("tok"),
            ls_version: None,
            source: "mock",
        })
        .unwrap();
        let res = client
            .retrieve_user_quota_summary("host", None, None, false)
            .unwrap();
        assert!(res.is_empty_groups);
        assert!(res.snapshots.is_empty());
        handle.join().unwrap();
    }

    #[test]
    fn ultra_multiplier_detection() {
        assert_eq!(
            detect_ultra_multiplier(Some("g1-ultra-tier"), Some("Ultra"), None).as_deref(),
            Some("20x")
        );
        assert_eq!(
            detect_ultra_multiplier(Some("g1-ultra-lite-tier"), Some("Ultra 5x"), None).as_deref(),
            Some("5x")
        );
        assert_eq!(
            detect_ultra_multiplier(Some("free"), Some("Free"), None),
            None
        );
    }
}

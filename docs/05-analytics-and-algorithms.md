# 05 — Analytics Engines, Exact Formulas & Algorithms

All formulas below are ported directly from verified implementations in `infinitex233/AGY-Monitor`, `yuhuan-dev/antigravity-usage-monitor`, `danieljov/agy-usage`, `ygreq/AntigravityUsageTracker`, `bush-le/agy-quota-tui`, `Sethu-madhav/antigravity-usage`, `rhymesofrivia/antigravity-token-usage-tracker`, and `Arylmera/Token-Dashboard`.

---

## 1. Speed & Latency Telemetry (Magpie Pure Decode TPS)

Use integer nanoseconds (`i128` epoch ms × `1e6` + 9-digit fractional nanos) before converting to `f64` seconds so float rounding never flips `0.5s` / `100ms` eligibility boundaries.

- **Total duration:** `end = finished_generating_at.or(if status != CLEARED { completed_at } else { None })`; `total_ns = end_ns - start_ns`.
- **TTFT:** `ttft_ns = parse_duration_ns(chat.time_to_first_token)`. Reject as `inconsistent_timing` if `ttft_ns > total_ns + 10_000_000` (10ms grace).
- **Overall request TPS:** `output_tokens / (total_ns / 1e9)` (requires `status == DONE`, `total_ns >= 500ms`, `output_tokens >= 50`, `!is_checkpoint`, `!is_image_gen`).
- **Stream TPS:** `output_tokens / (stream_ns / 1e9)` (`stream_ns >= 500ms` and `<= total_ns + 10ms`). Flag `buffered_hint = has_tool_calls && thinking_tokens > 0 && thinking_ns > stream_ns + 500ms`.
- **Pure Decode TPS (Magpie 2-pass algorithm):**
  1. `decode_ns = total_ns - ttft_ns`
  2. Pass 1 rejection:
     - `ttft_ns == None` → `missing_ttft`
     - `decode_ns < 100_000_000` (100ms) → `short_decode`
     - `decode_ns < 1_000_000_000 && ttft_ns > 4 * decode_ns` → `held_burst`
     - `output_tokens * 100_000 > decode_ns` (`> 10,000 tok/s`) → `speed_outlier`
  3. Pass 2 relative held-burst filter: per `model_key` with `>= 3` eligible samples, compute `baseline = median(rates)`. Reject any step where `rate > 3.0 * baseline && ttft_ns > 4 * decode_ns`.
- **Mergeable 2% log-binned histogram median (O(1) memory across sessions):**
  - Encode: `bin = max(0, floor(ln(rate) / ln(1.02)) + 400)` (`1 tok/s` sits at bin `400`).
  - Reconstruct midpoint: `exp((bin - 400 + 0.5) * ln(1.02))`.
  - Keep exact median for single-session views; sum histograms across multi-session rollups.
- **Carry-forward:** If the latest turn lacks a valid TPS, carry forward the nearest prior valid step of the same model within `120s`.

---

## 2. 10-Category Context Breakdown

Primary source: `chat.chatStartMetadata.contextWindowMetadata.tokenBreakdown.groups[]`, with independent fallback per missing group to `chat.promptSections[]`, `chat.tools[]`, `chat.messagePrompts[]` (estimator `ceil(utf8_bytes / 3)`).

| # | Category | Source Mapping |
|---|---|---|
| 1 | `system_prompt` | `TOKEN_TYPE_SYSTEM_PROMPT` children (excluding skills/rules/mcp) + `SUBAGENTS` + `PLUGINS` + group remainder |
| 2 | `user_rules` | `TOKEN_TYPE_RULES` / `USER_RULES` or section `{user_rules, rules}` (detail split on `<RULE[id]>`) |
| 3 | `skills` | `TOKEN_TYPE_SKILLS` or section `{skills, skill}` (classify `builtin`/`plugin`/`global`/`workspace`/`custom`) |
| 4 | `system_tools` | `TOKEN_TYPE_TOOLS` children that are NOT MCP tools |
| 5 | `mcp_tools` | `TOKEN_TYPE_MCP_TOOLS`, or `TOOLS` children with `MCP` in source/type or `mcp_`/`mcp-`/`call_mcp_tool` prefix (detail split by `# <serverName>`) |
| 6 | `checkpoint` | `CHAT_MESSAGES` children matching `CHECKPOINT`/`SUMMARY` or `<CONTEXT_SUMMARY>` |
| 7 | `assistant` | `CHAT_MESSAGES` matching `PLANNER_RESPONSE`/`ASSISTANT`/`MODEL` |
| 8 | `subagent` | `CHAT_MESSAGES` matching `SYSTEM_MESSAGE`/`SUBAGENT` or `<SYSTEM_MESSAGE>` |
| 9 | `user_input` | `CHAT_MESSAGES` matching `USER_INPUT`/`USER` + group remainder |
| 10 | `tool_results` | Remaining `CHAT_MESSAGES` (`GENERIC`, `VIEW_FILE`, `RUN_COMMAND`, `CODE_ACTION`, etc.) |

- When `CHAT_MESSAGES` has `gTokens > 0` without `children` but `messagePrompts` exists, proportionally scale buckets 6–10 to sum strictly to `gTokens` (assign floor remainder to largest bucket).
- **Trailing backfill:** If the final step lacks breakdown data, reuse `latest_breakdown_chat` provided no compaction occurred in between.

*(Note: Request payload upload speed tracking via local CloudCode MITM proxy is intentionally omitted from default v1 to keep AGY Observer 100% passive and read-only.)*

---

## 3. Cache Efficiency & 5-Reason Deterministic Attribution

- **Hit rate (Antigravity):** `cache_read / (new_input + cache_read)`.
  *(When `cache_create` is observed on external providers: include it in denominator and report `churn_rate = cache_create / denom` separately.)*
- **Estimated cache savings:** `cache_read * (r_input - r_cache_read) / 1_000_000` (only when model is priced).
- **Adjacent-step cache-miss attribution (`prev -> curr`):**
  Ignore cold start, `prompt_tokens < 4096`, `new_input < 2000`, or pure dilution where cached prefix held. Evaluate in strict physical priority:
  1. `compaction` (checkpoint crossed)
  2. `model_switch` (different model group / provider / billing channel)
  3. `ttl_expired` (`idle_gap_sec > family_ttl_sec`)
  4. `prefix_changed` (static channels `system_prompt`/`system_tools`/`mcp_tools`/`skills`/`user_rules` changed by `>= 64` single, `>= 100` total, or `>= 5%` & `>= 24` tokens, or detail signature hash changed)
  5. `upstream_miss`
- **Conservative penalty:** `min(missed_tokens * (r_input - r_cache), curr_new_input * r_input) / 1_000_000`.

---

## 4. Quota Forecasting, Hold Smoothing, Pacing & Reset Waves

### 4.1 Window Boundary / Rollover Detection (`danieljov`)
Between consecutive samples `(prev, curr)` in the same `(account, group, bucket_id)`:
```text
quota_increased    = curr.rem > prev.rem + 0.005
large_quota_jump   = curr.rem > prev.rem + 0.10
reset_moved        = curr.reset > prev.reset + 60s        // tolerates <=60s server jitter
reset_cleared      = prev.reset.is_some() && curr.reset.is_none()
reset_expired      = prev.reset <= curr.ts
disabled_changed   = prev.disabled != curr.disabled
both_full          = prev.rem >= 0.995 && curr.rem >= 0.995 && !prev.disabled && !curr.disabled

is_boundary = disabled_changed
           || (!both_full && (((reset_moved || reset_cleared) && (reset_expired || quota_increased))
                              || large_quota_jump))
```
- **Mid-window refill:** if boundary fires inside the same `reset_time` (`|Δreset| <= 60s`, `curr.rem > prev.rem + 0.10`), anchor `window_start = curr.ts` and rescale `budget_now` from `start_rem`.
- **Untouched 100% plateau normalization:** collapse trailing `>= 0.995` plateau (bounded to `1 × window_length`) so idle full accounts show `OnTrack (rate = 0)` instead of stuck in `Collecting`.

### 4.2 In-Window Reservation Hold Smoothing
Single reverse pass per window producing the tightest non-increasing upper envelope:
```rust
for i in (0..s.len() - 1).rev() {
    if !s[i].disabled && !s[i + 1].disabled && s[i].remaining < s[i + 1].remaining {
        s[i].remaining = s[i + 1].remaining;
    }
}
```
Applied to display series and `delta_used` totals so temporary in-flight holds never inflate consumption or create negative spikes.

### 4.3 Exponentially Weighted Least Squares (WLS) Burn Rate
- Use samples within `ts >= t0 - lookback(window)` (where `lookback = (window_len / 5).clamp(15m, 24h)`).
- Gate: requires `len >= 2 && span >= 15m` (else `Collecting`, unless `r0 <= 0.0` → `WillRunOut(t0)`).
- Weights: for `lookback >= 6h`, $w_i = \exp(-\max(0, t_{\text{end}} - t_i) / \tau)$ with $\tau = \text{lookback} / 4$; otherwise unweighted OLS ($w_i = 1$).
- With $x_i = (t_i - t_0)/3600\text{h}$, $y_i = \text{remaining}_i$:
  $$\bar{x} = \frac{\sum w_i x_i}{\sum w_i}, \quad \bar{y} = \frac{\sum w_i y_i}{\sum w_i}, \quad \text{slope} = \frac{\sum w_i (x_i - \bar{x})(y_i - \bar{y})}{\sum w_i (x_i - \bar{x})^2}$$
- Noise floor: if `!slope.is_finite() || slope.abs() < 1e-6` → `rate = 0.0`; else `rate = (-slope).max(0.0)` (fraction/hour).
- Outputs:
  - `hours_left = (reset_time - t0) / 3_600_000 ms`
  - `budget_now = hours_left / window_length_hours`
  - `safe_rate_per_h = r0.max(0.0) / hours_left` (daily = `× 24`)
  - `at_reset = (r0 - rate * hours_left).max(0.0)`
  - `empty_at = t0 + (r0 / rate)` if `rate > 0 && r0 / rate < hours_left`
  - Status: `Disabled` | `Collecting` | `WillRunOut` (`empty_at.is_some()`) | `Tight` (`at_reset < 0.10`) | `OnTrack`.

### 4.4 Pacing Corridor, Cycle Overlay, Hourly Profile & Reset Waves
- **Linear pacing corridor (`ygreq`):** `ideal_used = elapsed / total_cycle`, band `ideal_used ± 5%` clamped `[0, 100]`, 11 points (`0%..100%`). Flags `OVER_BURNING` / `ON_TRACK` / `UNDER_BURNING`.
- **Cycle-over-cycle overlay:** Last 4 distinct cycles (grouped with `<= 60s` reset jitter tolerance, NOT exact string equality!), mapped onto shared `0..window_hours` X-axis.
- **Today vs Yesterday hourly profile:** Pre-filled 24-slot arrays `[00..23]` in **local timezone** (fixing `ygreq`'s UTC-boundary quirk).
- **Early-reset bonus wave detector (`bush-le`):** Flags weekly refills when `detected_at < prev_reset - 300s` and (`prev < 0.90 && curr >= 0.95` OR `curr - prev >= 0.25` OR `new_reset - prev_reset >= 86400s`). Deterministic 128-bit double-FNV-1a `event_id`. Correlates globally across `>= 2` profiles inside a bounded `1800s` sliding window diameter.

---

## 5. Heatmaps (Calendar Grid & 7×24 Matrix)

1. **GitHub-style weekday calendar grid:** 7 rows (Mon–Sun) × `16 | 26 | 52` columns, Monday-aligned, ending on current week's Sunday (future days blank).
   - **Metrics:** `total`, `new_input`, `cache_read`, `output`, `thinking`, `cache_hit_pct` (summary uses weighted ratio across window, NOT sum of daily %), `est_cost`, `sessions`.
   - **Quantization:** configurable — default empirical quartiles over nonzero days (`q1, q2, q3`; linear fallback if `< 4` active days) or max-relative `[0.15, 0.35, 0.65]`.
   - **Terminal rendering:** 24-bit TrueColor GitHub greens `[(22,27,34), (14,68,41), (0,109,50), (38,166,65), (57,211,83)]` → xterm-256 `[236, 22, 28, 35, 46]` → plain ASCII `["·","░","▒","▓","█"]`. Fix month-header drift (`cols_skip = ceil(len(name)/2)`) and suppress partial col-0 month when col-1 starts a new month.
   - **Web / GPUI rendering:** continuous perceptual ramp (`color-mix(in oklab, accent pct%, transparent)` or linear OKLab lerp in GPUI) with interactive hover tooltips.
2. **7×24 Day-of-Week × Hour-of-Day matrix:** Local timezone `(dow, hour)` turns/tokens revealing peak coding rhythm.

---

## 6. Subagent Attribution, Tool/MCP Cost & Model Efficiency

- **Parent ↔ subagent/Swarm tree:** Joins `sessions.parent_conversation_id`, `spawner_conversation_id`, `nesting_depth`, `parent_references`, and `invoke_subagent` results. Excludes sidechain/subagent turns from root-level user turn counts and prompt-retry rules while summing both direct and rolled-up subtree costs.
- **O(N) Tool & MCP Cost Attribution (`Arylmera`):** Pre-aggregate `sibling_counts` per assistant turn and `_tool_result` sizes in two linear passes:
  ```text
  attributed_cost = (parent_output_cost / sibling_tool_count) + cost_as_input(result_tokens, parent_model)
  ```
  Group MCP servers by parsing `mcp__<server>__<tool>` / `call_mcp_tool`.
- **Plan vs Execute phase split:** Classify turns touching `Read/Grep/Glob/Search/WebFetch/Subagent/Skill` as **Plan**, `Edit/Write/CodeAction/RunCommand` as **Execute**, else **Other**.
- **Model efficiency leaderboard:** `cost_per_accepted_edit = total_model_cost / accepted_edits` (edits with `is_error == 0` on both call and result).

---

## 7. 10-Rule Optimization Tips Engine (+ Verbosity)

Every tip uses deterministic key `<category>:<scope>` and honors a 14-day dismissal window stored in `dismissed_tips`.

| # | Rule Key | Window | Trigger Condition |
|---|---|---|---|
| 1 | `cache` | 7d / project | `(cache_read + cache_create) > 100k` AND `hit_rate < 40%` |
| 2 | `repeat-file` | 7d / project+file | Same file read/edited `> 10` times (top 10) |
| 3 | `repeat-bash` | 7d / project+cmd | Identical command executed `> 15` times (top 10) |
| 4 | `right-size` | 7d / project | `>= 10` root heavy-tier turns with `output_tokens < 500` where cheaper tier saves `>= $1.00` (counterfactual only when both priced) |
| 5 | `tool-bloat` | 7d / project | `>= 5` tool results with `result_tokens > 50k` |
| 6 | `subagent-outlier` | 7d / agent | Subagent with `>= 10` turns where `max(in+out) > 6× mean && max > 50k` |
| 7 | `waste-retry` | 7d / session | `>= 2` identical root user prompts (`len >= 8`) sent within `600s` |
| 8 | `waste-aborted` | 7d / project | `>= 5` root turns with `output_tokens < 100 && new_input > 5k` |
| 9 | `stuck-loop` | 7d / session | `>= 4` consecutive identical `(tool_name, target)` calls. **Guard:** for `target_is_partial` tools (`Read`/`Edit`/`Write`/`Grep`/`Glob`/`WebFetch`/`Subagent`/`Skill`), non-error calls break the run (only consecutive *errors* flag a loop!) |
| 10 | `anomaly` | 30d / project | Per-session cost population Z-score `> 3.0σ` (`>= 5` sessions, `stdev > 0`) |
| + | `verbosity` (view) | selectable | Ranks user prompts (`chars >= min_chars`) by `prompt_chars / max(output_tokens, 1)` |

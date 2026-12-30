# 04 — Zero-Hardcoding Engine (Models, Limits, Pools, Pricing & Accounts)

The core promise of AGY Observer is **automatic adaptation**: when Google, Anthropic, OpenAI, or any other provider ships a new model, context window, quota pool, tier multiplier, or pricing change, AGY Observer adapts without code edits or hardcoded `match` ladders.

---

## 1. Dynamic Model Identity & Enum Resolution

### 4-Tier Global Registry (Persisted in SQLite `model_registry`)
Every model observed from any source populates a persistent cross-session registry `(enum_id, raw_id, canonical_slug, display_name, provider, max_tokens, max_output_tokens, pricing_type, deprecated_by, last_seen_at)`:

1. **Live LS RPCs (highest authority):**
   - `GetAvailableModels` → `ModelDetails` (`model` enum ↔ string key ↔ `displayName` + `deprecatedModelIds` rerouting map).
   - `GetCascadeModelConfigs` / `GetCascadeModelConfigData` → merge `clientModelConfigs` > `cachedCascadeModelConfigs` > `battleModeModelConfigs`.
2. **Per-step runtime metadata:**
   - `Step.metadata.model_info` (`model_id`, `model_name`, `display_name`, `vertex_model_id`).
   - `ChatModelMetadata.response_model` / `response_model_full` / `model_display_name`.
3. **Cross-session learned `gen_metadata` mappings:**
   - Whenever any `.db` contains a `gen_metadata` row with **both** a valid `f1->f19` string (non-empty, not starting with `M`/`MODEL_`, not all digits — prevents `Sethu-madhav` BUG-010 phantom seeding!) AND `f1->f20["model_enum"]`, bind **both** `N` and `1000 + N` globally in `model_registry` (so Session B automatically resolves an enum even if Session B omitted `f19`).
4. **`transcript.jsonl` `model` field & `agy models` CLI stdout.**

### 7-Level Per-Step Model Evidence Chain
For each step, pick the first valid non-empty, non-unspecified, non-generic-BYOM value:
1. `usage.model` (`metadata.modelUsage` or `retryInfos[0].usage`)
2. `chat.usage.model`
3. `chat.model`
4. `metadata.generatorModel`
5. `metadata.modelInfo.modelName`
6. `plannerConfig.planModel`
7. `chat.responseModel`

*(For `.db` rows, combine with `Sethu-madhav`'s direct `last_step_index` anchor and binary-search preceding anchor fallback.)*

### Compaction Step Donor Inference (`CHECKPOINT`)
When a `CORTEX_STEP_TYPE_CHECKPOINT` step omits its model, run a 4-pass neighbor search:
1. Backward same-provider → 2. Forward same-provider → 3. Backward any explicit → 4. Forward any explicit.

### Generic Algorithmic Variant Normalization
- Preserve `model_raw` for drill-down and exact pricing lookups (tiered keys like `gemini-3.8-flash-low` must match **before** base keys).
- Compute `model_canonical` via end-anchored (`$`) regex stripping known effort/routing suffixes (`-(low|medium|high|xhigh|thinking|control|tiered|n|agent)$`), never accidentally truncating future version tags like `-ultra-v2`.
- **Honest unknown fallback:** Never collapse unknown enums onto `"gemini-3.8-flash"` or any hardcoded default. Emit `unknown-model-<enum_id>` (or `unknown`) and auto-backfill display names whenever any future scan or RPC learns that enum.

### Billing Channel Classification
Classify each model dynamically: `official` | `external_custom` | `gemini_api` | `vertex_ai` using:
- `" · <Source>"` label suffix
- `agy-ext-*` / `custom-*` / `*_BYOK`
- `tokenizerType == LLAMA_WITH_SPECIAL`
- `pricingType == MODEL_PRICING_TYPE_BYOK`
- Unregistered high placeholder enums (`MODEL_PLACEHOLDER_M1200..M1650`)

---

## 2. Dynamic Context Window & Output Limits

Resolution order (no hardcoded `200K` / `512K` assumptions):
1. Per-step `chat.chatStartMetadata.contextWindowMetadata.maxContextTokens`
2. `ModelDetails.maxTokens` (from `GetAvailableModels`) or `modelExperiments.experiments.CASCADE_USE_EXPERIMENT_CHECKPOINTER.stringValue` → JSON `max_token_limit`
3. `Step.metadata.model_info.max_tokens`
4. Fallback: `None` (`unknown`) — context pressure % displays as `unknown` rather than guessing. When `max_tokens` is known, compute pressure dynamically:
   - `< 50%` → `HEALTHY`
   - `50% – 75%` → `MODERATE`
   - `> 75%` → `HIGH (consider /compact)`

---

## 3. Dynamic Quota Pools, Windows & Tier Multipliers

Zero hardcoded pool names (`gemini-weekly`, `3p-weekly`, `"Gemini Models"`, `"Gemini 4 Argon"` are NEVER hardcoded):

1. **Dynamic keying & ordering (`danieljov`):**
   - Key every bucket by `(group, bucket_id)`.
   - Order groups by order of appearance in the latest timestamp batch.
   - Within each group, order buckets by `window_length` descending (unknown windows last), then `(window, bucket_id)`.
2. **Dynamic window duration parser:**
   - `"weekly"` → `7d`, `"daily"` → `24h`, arbitrary `<n>h | <n>d | <n>w` (reject `0`, leading zeros, signs; cap analysis bound at `<= 7d`).
   - Fallback window inference when `window` string omitted: if `reset_time <= now + 6h` → `"5h"`, else `"weekly"`.
   - Dynamic forecast lookback: `(window_length / 5).clamp(15m, 24h)` (`weekly → 24h`, `daily → 288m`, `5h → 1h`, `1h → 15m`).
3. **Collision-only label disambiguation:**
   - Format label as `"{group} · {window}"`.
   - Append `" ({bucket_id})"` **only** when two buckets in the same batch share the exact `(group, window)`.
4. **Dynamic sibling family extraction (`bucket_family`):**
   - Find `window` as a `-`/`_`-delimited token from the right (`"gemini-argon-weekly"` + `"weekly"` → `"gemini-argon"`).
   - Detects orphaned shorter-window siblings when a longer-window sibling in the same family hits `<= 0.005` and disappears from API output.
5. **Pro/Ultra dedicated pool synthesis (`yuhuan-dev`):**
   - If `RetrieveUserQuotaSummary` groups a model inside a shared pool, compare per-model `clientModelConfigs[].quotaInfo` against the group baseline using `|Δfrac| <= 0.015 && |Δreset| <= 120s`.
   - If any model diverges significantly, dynamically synthesize a dedicated pool entry for it.
6. **Ultra tier multiplier extraction:**
   - From `userTier.{id, name, description}`:
     - `5x` if matches `/(?:^|[-_\s])5x(?:$|[-_\s])|ultra[-_]?lite/i`
     - `20x` if matches `/(?:^|[-_\s])20x(?:$|[-_\s])/i` or `id == "g1-ultra-tier"` or `/^g1-ultra(?:-[a-z0-9]+)?-tier$/i` (excluding `lite`/`5x`).
7. **Dynamic 2-pass group-to-model matching (`orrisroot`):**
   - Parse `group.description` for model lists (`"Models within this group: ..."`, split on `,` and `" and "`); fallback to cleaned `group.name` split on `" and "`, `,`, `/`, `&`.
   - Score each model against group labels with ranked tuple `(match_tier, label_len)`:
     `3` exact normalized name > `2` word-bounded prefix > `1` ordered token subsequence in display name > `0` ordered token subsequence in model ID.
   - Pass 2 matches remaining unmatched groups against unmatched models.

---

## 4. Dual-Layer Dynamic Pricing Engine (Strict-Null Rule)

**Priority order for cost estimation (always labeled `estimated` unless server-reported):**
1. **Server-reported `AgentStateUpdate.cost_summary.pricing`** (`ModelPricingInfo`) when available from live stream.
2. **Cached remote LiteLLM catalog** (`model_prices_and_context_window.json`, opt-in online sync, **6h TTL**, `inFlight` dedup, 5m error cooldown) — `exactIndex` (lowercased + strip `models/`) + unambiguous `suffixIndex` (segment after `/`).
3. **User-overridable local `pricing-catalog.json`** (merged with bundled default by `updatedAt` timestamp):
   ```json
   {
     "schemaVersion": 1,
     "catalogVersion": "2026-12-30",
     "updatedAt": "2026-12-30T00:00:00Z",
     "pricing": {
       "<model-slug>": {
         "input": 0.0,
         "cache": 0.0,
         "output": 0.0,
         "imageOutput": 0.0,
         "family": "gemini",
         "phases": [
           { "from": "2026-01-01T00:00:00Z", "until": "2026-06-01T00:00:00Z", "input": 0.0, "cache": 0.0, "output": 0.0 }
         ]
       }
     }
   }
   ```
   - **Time-phased lookup:** matches step `created_at` against half-open `[from, until)`. Track `phase_epoch` (count of crossed phase boundaries) to auto-invalidate cached cost aggregates when promotional rates flip.
   - **Strict validation:** rates must be finite numbers in `[0, 10_000]`; reject rows where `input == 0 && output == 0` (blocks null/zero pseudo-prices).
4. **Resolution cascade (tiered before base!):**
   `exact model_id` → `raw_model_key` → `response_model` → `tiered_slug` → `tiered_dashed_slug` → `canonical_slug` → `dashed_slug` → `base_tierless_slug` → strip `-(high|low|medium|thinking|c)` → strip `models/` → segment after `/` → `head` before source separator.
5. **5-category cost formula (USD per 1M tokens):**
   ```text
   cost = (new_input * r_input
         + cache_read * (r_cache_read ?? r_input)
         + cache_create * (r_cache_create ?? r_input)
         + candidate_out * effective_out_rate
         + thinking_out * (r_reasoning ?? effective_out_rate)) / 1_000_000
   ```
   *(If `candidate_out`/`thinking_out` aren't split on a legacy source, apply `effective_out_rate` to `total_output`.)*
6. **Strict-null rule:** If no entry matches, return `cost: None` (`pricing_status = "unpriced"`) and list the model under `unpriced_models` — **never** fabricate `$0` or silently borrow a different model's rate.

---

## 5. Multi-Account Isolation & Dynamic Best-Account Ranking

- **Zero-config discovery (`bush-le`):**
  - Always include `host` profile (real `$HOME` resolved from `/etc/passwd`).
  - Auto-discover `~/.gemini-pro*` and `~/.agy-profile*` directories (natural sort by trailing integer: `agy2`, `agy3`, ..., `agy10`).
  - Optionally probe `toolbox list --containers` and `distrobox list --containers` in parallel (`env_clear()`, 5s timeout).
  - Config override: `~/.config/agy-observer/config.toml` (max 12 profiles, strict allowlist, **no arbitrary shell commands**).
- **Environment isolation trick for isolated `$HOME`:**
  Set `HOME=<profile_dir>`, **`DBUS_SESSION_BUS_ADDRESS=""`**, and **`SSH_CONNECTION="127.0.0.1 1234"`** so `agy` bypasses the host desktop keyring and uses the profile's own OAuth token file.
- **Generalized Dynamic Best-Account Ranking:**
  For **every** distinct quota group discovered across active snapshots (NOT hardcoded to Gemini/Claude!), pick the account maximizing the lexicographic tuple:
  ```text
  eff_frac      = min(remaining_shortest_window, remaining_weekly)  // default 1.0 if omitted
  eff_bucket    = round(eff_frac * 100.0) as i64                    // 1% granularity
  wk_bucket     = round(remaining_weekly * 1000.0) as i64           // 0.1% granularity
  sooner_score  = if shortest_window < 1.0 { -reset_epoch } else { i64::MIN }
  rank_key      = (eff_bucket, wk_bucket, sooner_score)
  ```
  Prefers accounts with more headroom, breaking ties by weekly reserve and then whichever short window resets **sooner** so burned capacity recovers faster.

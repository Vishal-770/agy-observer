# 03 — Language Server Discovery, Connect-RPC & Safe CLI Fallback

Grounded in reconstructed `.proto` definitions from `jkfujinami/antigravity-client` and runtime code from `NaxonM/agy-token-monitor`, `ddarkr/antigravity-token-monitor`, `mesomya/openusage-windows`, `yuhuan-dev/antigravity-usage-monitor`, `Jacksunwei/agy-companion`, and `danieljov/agy-usage`.

---

## 1. 4-Tier Cross-Platform Language Server Discovery

Antigravity `2.37+` / `2.43+` **stopped passing `--csrf_token` on the LS process command line**. Always run discovery in this exact order (caching valid endpoints for ~30s, re-probing before reuse):

### Tier 1 — Runtime Environment Variables (Fastest inside Antigravity)
- `ANTIGRAVITY_LS_ADDRESS` (`host:port`) + `ANTIGRAVITY_CSRF_TOKEN`
- Respect `ANTIGRAVITY_APP_DATA_DIR` when set.
- Probe `http://127.0.0.1:<port>` then `https://127.0.0.1:<port>`.

### Tier 2 — Daemon Descriptor Files (Mandatory for Antigravity 2.37+)
- Scan `<app_data_dir>/daemon/*.json` (e.g. `hub_<port>.json`), sorted by `mtime` descending (check up to 15 newest files).
- Observed schema:
  ```json
  {
    "pid": 20564,
    "httpsPort": 53829,
    "httpPort": 53830,
    "lsVersion": "2.37.0",
    "csrfToken": "<redacted>"
  }
  ```
- Verify PID liveness (`kill(pid, 0)` on Unix) before probing.
- Probe `("http", httpPort)` first (no TLS handshake), then `("https", httpsPort)`.

### Tier 3 — OS Process & Listening Port Scan (Legacy / Multi-Window / IDE / CLI)
- **Linux:** `ps -ww -eo pid,ppid,args` (binaries: `language_server_linux_x64`, `language_server_linux_arm`, `language_server`, or `agy`; exclude `grep`/`graftcp`). Listening ports via `/proc/<pid>/fd` socket inodes matched against `/proc/net/tcp{,6}` state `0A`, fallback `lsof -Pan -p <pid> -iTCP -sTCP:LISTEN` → `ss -H -tlnp` → `netstat -tulpn`.
- **macOS:** `/bin/ps -ax -o pid=,command=` (`language_server_macos_arm`, `language_server_macos`, `language_server`). Listening ports via `lsof -nP -iTCP -sTCP:LISTEN -a -p <pid>`. (LS opens sockets in order **HTTPS → HTTP → LSP**.)
- **Windows:** PowerShell `Get-CimInstance Win32_Process | Where-Object { $_.Name -like "*language_server*" } | Select-Object ProcessId, CommandLine | ConvertTo-Json -Compress` with `CREATE_NO_WINDOW = 0x0800_0000`. **Gotcha:** `ConvertTo-Json` returns a bare JSON object when exactly 1 process matches — normalize to an array! Ports via `netstat -ano -p TCP` or `Get-NetTCPConnection -State Listen`.
- **Windsurf / Codeium collision disambiguation:**
  - Rank `0` (preferred): `--ide_name` or `--app_data_dir` flag explicitly matches `antigravity` or `antigravity-ide`.
  - Rank `1` (fallback): executable path contains `/antigravity/` or `\antigravity\`.
- **CLI flag regexes** (match both `--flag val` and `--flag=val`):
  - `--csrf_token[=\s]+([a-f0-9-]+)`
  - `--extension_server_port[=\s]+(\d+)`
  - `--workspace_id[=\s]+([^\s]+)`
  - `--hub-port` / `--http-port`
- **Multi-LS support:** Multiple IDE windows spawn multiple LS PIDs. Discover **all** live instances, merge trajectory summaries (prefer highest `lastModifiedMs`, tie-break `stepCount`), and keep a `conversation_id -> LsEndpoint` affinity map.

### Tier 4 — WSL & Offline Fallback
- Inside WSL: native Linux Tier 2/3 works if Remote-WSL runs a Linux LS; otherwise check `/mnt/c/Users/<WinUser>/.gemini/antigravity/daemon/*.json` (reachability depends on WSL2 mirrored vs NAT networking).
- If no LS responds, transition cleanly to offline local SQLite/JSONL telemetry + `agy -p "/usage"` CLI fallback. Never crash or spin-poll.

---

## 2. Connect-RPC Wire Format, Auth & Streaming Framing

- **Base URL:** `{http|https}://127.0.0.1:{port}/exa.language_server_pb.LanguageServerService/{Method}`
- **Required headers (unary JSON):**
  - `Content-Type: application/json`
  - `Connect-Protocol-Version: 1`
  - `X-Codeium-Csrf-Token: <csrf>` (and `x-antigravity-csrf-token: <csrf>` per `agy-companion` dual-header safety)
  - `Accept-Encoding: identity`
- **TLS:** Loopback HTTPS uses a self-signed certificate — scope invalid-cert allowance **strictly** to `127.0.0.1` / `[::1]` loopback clients only.
- **Liveness probe:** `POST .../GetUserStatus` with `{}` (`200 OK` confirms both liveness and valid CSRF). Fallback: `Heartbeat` with `{"uuid":"00000000-0000-0000-0000-000000000000"}`.
- **Connect server-streaming framing (`application/connect+json` over HTTP/2):**
  Every message is wrapped in a 5-byte envelope:
  ```text
  [ flags: 1 byte (0x00 = data, 0x02 = end-of-stream) ] [ length: u32 big-endian ] [ JSON payload ]
  ```
  Empty request `{}` encodes as `[0x00, 0x00, 0x00, 0x00, 0x02, b'{', b'}']`.
- **Proto3 JSON deserialization rule:** `uint64` token counters serialize as JSON **strings** in Connect JSON (and sometimes numbers). Use strict allowlist structs (no `serde_json::Value` bloat, no `deny_unknown_fields` for forward compatibility) with a custom `deserialize_u64_from_str_or_num` visitor.

---

## 3. Authoritative `LanguageServerService` Method Reference

### 3.1 `GetUserStatus`
- **Request:** `{}` (or optional `{ metadata: { ideName, extensionName, ideVersion, locale } }`).
- **Key response fields (`UserStatus`):**
  - `userStatus.userTier` (**AUTHORITATIVE** — prefer `userTier.name`, `userTier.id`, `userTier.description`, `userTier.availableCredits[]`).
  - **Pitfall:** Do NOT use legacy `planStatus.planInfo.planName` as tier label — it returns `"Pro"` for Google AI Ultra and other paid tiers!
  - `userStatus.planStatus`: `availablePromptCredits`, `usedPromptCredits`, `availableFlowCredits`, `usedFlowCredits`, `availableFlexCredits`, `usedFlexCredits`, `planStart`, `planEnd`.
  - `userStatus.cascadeModelConfigData.clientModelConfigs[]` (embedded fallback model catalog).

### 3.2 `RetrieveUserQuotaSummary`
- **Request:** `{}` (or `{ "forceRefresh": true }` on manual refresh / post-turn settle).
- **Key response fields (`v1internal.RetrieveUserQuotaSummaryResponse`):**
  - `response.groups[]` (`QuotaSummaryGroup`): `displayName`, `description`, `buckets[]`.
  - `response.buckets[]` (`QuotaSummaryBucket`): `bucketId`, `displayName`, `window` (e.g. `"5h"`, `"weekly"`), `remainingFraction` (`0.0..=1.0`) OR `remainingAmount`, `resetTime` (ISO-8601 UTC), `description`, `disabled`.
- **Edge cases:**
  - `disabled == true` → preserve as disabled (often happens to `5h` when `weekly` hits `0`).
  - **Proto3 zero-omission:** if `remainingFraction` is omitted AND `disabled != true` AND `resetTime > now` → interpret as `0.0` (100% exhausted), NOT `1.0`.
  - **Workspace / PAYG / Enterprise:** returns empty `groups: []` — never treat as exhausted; show informational state and fall back to per-model `quotaInfo` / credits.

### 3.3 Dynamic Model Catalog RPCs
1. **`GetAvailableModels`** (`{ forceRefresh?: bool }`) — richest source:
   - `response.models`: map `<canonical_model_id> -> ModelDetails`:
     - `displayName`, `model` (enum int/name — links enum ↔ canonical ID!), `vertexModelId`
     - **`maxTokens`**, **`maxOutputTokens`**, `tokenizerType`
     - `quotaInfo { remainingFraction, resetTime }`
     - `apiProvider`, `modelProvider`, `isInternal`, `disabled`, `recommended`, `beta`, `preview`
     - `supportsImages`, `supportsThinking`, `thinkingBudget`, `thinkingLevel`, `supportsRawThinking`, `supportsAdaptiveThinking`, `supportsVideo`, `supportsPdf`, `supportsDeferredToolLoading`
     - `modelExperiments.experiments.CASCADE_USE_EXPERIMENT_CHECKPOINTER.stringValue` → JSON `max_token_limit`
   - `response.deprecatedModelIds`: map `<old_id> -> { newModelId, oldModelEnum, newModelEnum }` (auto-reroutes deprecated models dynamically!).
   - `response.agentModelSorts[]`, `response.tieredModelIds { flashLite, flash, pro }`.
2. **`GetCascadeModelConfigs`** / **`GetCascadeModelConfigData`** (`{}`):
   - `clientModelConfigs[]`: `label`, `modelOrAlias { model | alias }`, `modelId`, `creditMultiplier`, `pricingType` (`STATIC_CREDIT` | `API` | `BYOK`), `disabled`, `provider`, `quotaInfo`, `allowedTiers`, `tagTitle`.
   - `clientModelSorts[]`: UI/quota groupings directly from server.
   - `GetCommandModelConfigs` acts as fallback if needed.
3. **`GetModelStatuses`**: live model availability messages.

### 3.4 Trajectory & Step Recovery RPCs
- **`GetAllCascadeTrajectories`**: `{ excludeSubtrajectories: false }` → map `{ [cascadeId]: CascadeTrajectorySummary }` (handle both object-map and array shapes defensively).
- **`GetCascadeTrajectory`**: `{ cascadeId, trajectoryVerbosity: 3 (FULL), disableRehydration: true }` → full `Trajectory` with `steps`, `generatorMetadata`, `parentReferences`, `metadata` (`CortexTrajectoryMetadata`: `parentConversationId`, `rootConversationId`, `subagentSpec`, `nestingDepth`).
- **`GetCascadeTrajectorySteps`**: `{ cascadeId, stepOffset, trajectoryVerbosity: 2, disableRehydration: true }` (incremental watermarked fetching).
- **`GetCascadeTrajectoryGeneratorMetadata`**: `{ cascadeId, generatorMetadataOffset, includeMessages: false }` (lightweight telemetry without huge message bodies!).
  - Contains `chatModel`: `responseModel`, `responseModelFull`, `modelDisplayName`, `usage`, `modelCost`, `creditCost`, `retries`, `retryInfos`, `consumedCredits`, `timeToFirstToken` (Duration `"0.85s"`), `streamingDuration`, and **`chatStartMetadata.contextWindowMetadata`**:
    - `estimatedTokensUsed`, `truncationReason`, `maxContextTokens`
    - **`tokenBreakdown { totalTokens, groups[] { name, numTokens, source, type, children[] } }`** (`SYSTEM_PROMPT`, `TOOLS`, `RULES`, `MCP_TOOLS`, `SKILLS`, `SUBAGENTS`, `CHAT_MESSAGES`, `WORKFLOWS`, `PLUGINS`).
- **`GetCascadeTrajectoryExecutorMetadatas`**: `{ cascadeId, executorMetadataOffset }`.
- **Historical session recovery (`ddarkr` pattern):** any `conversation_id` found on disk (`brain/` or `conversations/`) missing from `GetAllCascadeTrajectories` can still be queried directly by `GetCascadeTrajectory` + `GetCascadeTrajectoryGeneratorMetadata` when LS is running.

### 3.5 Live Push Streaming RPCs (Replaces Deprecated Reactive Streams)
- **`JetboxSubscribeToSummaries`** (`Content-Type: application/connect+json`): push-based notifications whenever any session changes; marks cascades dirty for bounded `Semaphore`-throttled watermarked step fetches.
- **`StreamAgentStateUpdates`**:
  - Request: `{ conversationId, subscriberId, initialStepsPageBounds, trajectoryVerbosity: 3, disableRehydration: true, enableLatencyTelemetry: true }`.
  - **CRITICAL:** `subscriberId` **MUST be globally unique** (e.g. `agy-observer-{pid}-{uuid}`), never raw `cascadeId`, or it evicts the IDE's own stream!
  - `mainTrajectoryUpdate.stepsUpdate` is **sparse & index-addressed**: apply `steps[indices[i]] = steps[i]` — never append blindly.
  - **`costSummary` (`ConversationCostSummary`)**: includes server-provided `pricing: ModelPricingInfo { inputPricePerMillionTokens, outputPricePerMillionTokens, cacheReadPricePerMillionTokens, modelName }`, `turnCosts`, `subagentCosts`, and `total` (`input`, `cacheRead`, `output`, `thinking`, `response`, `tools`, `toolBreakdown`, `estimatedCostUsd`).
- **DO NOT CALL:** `StreamCascadeReactiveUpdates`, `StreamCascadeSummariesReactiveUpdates`, `StreamCascadePanelReactiveUpdates`, `StreamUserTrajectoryReactiveUpdates` (all deprecated/removed).

---

## 4. Safe `agy` CLI Fallback Runner (`agy -p "/usage"` & `agy models`)

Used when the Language Server is closed (or for isolated multi-account `$HOME` profiles):

### Invocation Hygiene
- **Quota command:** `agy --log-file /dev/null --print-timeout 40s -p /usage --output-format json`
- **Model catalog:** `agy models` (tab-separated `<model_id>\t<display_name>[\t<extra>]`, strip `\r` progress lines)
- **Immutable empty CWD:** Run inside `/usr/share/empty`, `/var/empty`, or `~/.local/share/agy-observer/empty-workspace` (`0500`) so `agy` cannot auto-load untrusted workspace `.gemini/settings.json` hooks or `.mcp.json` servers.
- **Env hardening:** `CI=1`, `DEBIAN_FRONTEND=noninteractive`, `BROWSER=none`, `ANTIGRAVITY_BROWSER=none`; on Windows `CREATE_NO_WINDOW` + `SW_HIDE`.
- **Process-group safety:** Unix `process_group(0)` + concurrent stdout/stderr reader threads (prevents pipe deadlock) + 25s–40s hard timeout + atomic cancel flag + `kill_process_group(pid, SIGKILL)` on timeout/drop.
- **`ETXTBSY` retry:** Retry errno 26 up to 20×10ms (guards against concurrent binary updates).

### Output Parsing & Edge Cases
- Slice stdout from first `{` to last `}` to survive stray startup warnings.
- Primary path: parse `command.data.groups[].buckets[]`.
- Fallback path: if `groups` missing/empty, parse tab-separated `response` lines (`group\tbucket\t99%\treset_time`).
- `reset_time` sanity checks: treat `null`, `""`, epoch `<= 0` (incl. Go `0001-01-01T00:00:00Z`), `< 2000-01-01`, or `> 2100-01-01` as `None`.
- Clamp `remaining_fraction` to `0.0..=1.0`, reject NaN/Inf.
- Token fields in `agy --output-format json` follow the exact same semantics (`input_tokens` excludes `cache_read_tokens`; `thinking_tokens` is a subset of `output_tokens`).

---

## 5. Security, Privacy & Redaction Policy

1. **Zero credential logging or persistence:** Never write `csrfToken`, OAuth tokens, JWTs (`eyJ...`), API keys (`sk-`, `pk-`, `api_`, `secret_`), `authorization` headers, emails, or account IDs into logs, SQLite, or exported reports. Redact as `[REDACTED]`.
2. **Path sanitization:** Scrub home directory prefixes (`/home/<user>`, `/Users/<user>`, `C:\Users\<user>`) from UI-facing error messages and diagnostic exports.
3. **No binary scraping or default OAuth refresh:** Explicitly **do NOT** scrape Google OAuth `client_id`/`client_secret` from binaries (unlike `sidequest-chain`) and **do NOT** read `state.vscdb` OAuth tokens in default mode — stick to loopback LS Connect-RPC and `agy -p "/usage"`.
4. **Symlink escape guard:** Validate resolved canonical paths stay inside configured scan roots; open files with `O_NOFOLLOW` where supported.
5. **Redacted exports by default:** Step/transcript exports omit prompt and response plaintext unless the user explicitly passes `--include-content`.

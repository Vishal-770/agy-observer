use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use agy_rpc::{ContextBreakdown, ContextChild};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledSkillInfo {
    pub name: String,
    pub source: String, // "plugin" | "global" | "agent" | "builtin"
    pub plugin_name: Option<String>,
    pub description_bytes: usize,
    pub full_bytes: usize,
    pub prompt_tokens_est: u64,
    pub full_tokens_est: u64,
    pub all_sessions_tokens_est: u64,
    pub share_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerCost {
    pub server: String,
    pub tool_count: usize,
    pub schema_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginCost {
    pub plugin: String,
    pub skill_count: usize,
    pub skill_tokens_est: u64,
    pub skill_all_sessions_est: u64,
    pub mcp_tokens: u64,
    pub total_per_turn: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillsAndToolsReport {
    pub skills_observed_total: Option<u64>,
    pub skills_total_est: u64,
    pub total_turns_basis: u64,
    pub skills: Vec<InstalledSkillInfo>,
    pub mcp_index_tokens: u64,
    pub mcp_servers: Vec<McpServerCost>,
    pub tools: Vec<ContextChild>,
    pub tools_total: u64,
    pub system_sections: Vec<ContextChild>,
    pub system_total: u64,
    pub plugins: Vec<PluginCost>,
    pub context: Option<ContextBreakdown>,
}

fn default_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn est_tokens_from_bytes(bytes: usize) -> u64 {
    if bytes == 0 {
        0
    } else {
        (bytes as f64 / 3.5).ceil() as u64
    }
}

/// Parses YAML frontmatter `name` and `description` from a `SKILL.md` file without a YAML crate.
pub fn parse_skill_frontmatter(text: &str) -> (Option<String>, String) {
    let trimmed = text.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed.strip_prefix("---") else {
        return (None, String::new());
    };
    let rest = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .unwrap_or(rest);
    let end_pos = rest.find("\n---").or_else(|| rest.find("\r\n---"));
    let Some(end) = end_pos else {
        return (None, String::new());
    };
    let fm = &rest[..end];

    let mut name: Option<String> = None;
    let mut desc = String::new();
    let mut in_desc_block = false;

    for line in fm.lines() {
        let l = line.trim_end();
        if in_desc_block {
            if l.starts_with(' ') || l.starts_with('\t') {
                if !desc.is_empty() {
                    desc.push(' ');
                }
                desc.push_str(l.trim());
                continue;
            }
            if l.trim().is_empty() {
                continue;
            }
            in_desc_block = false;
        }
        if let Some(v) = l.strip_prefix("name:") {
            let val = v.trim().trim_matches('"').trim_matches('\'');
            if !val.is_empty() {
                name = Some(val.to_string());
            }
        } else if let Some(v) = l.strip_prefix("description:") {
            let val = v.trim();
            if val == ">"
                || val == "|-"
                || val == ">"
                || val == "|"
                || val == ">-"
                || val.is_empty()
            {
                in_desc_block = true;
            } else {
                desc = val.trim_matches('"').trim_matches('\'').to_string();
            }
        }
    }
    (name, desc)
}

fn collect_skill_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let direct = p.join("SKILL.md");
            if direct.is_file() {
                out.push(direct);
            } else {
                // Handle one nested level (e.g. plugin/skills/group/SKILL.md).
                collect_skill_files(&p, out);
            }
        } else if p.file_name().is_some_and(|n| n == "SKILL.md") {
            out.push(p);
        }
    }
}

/// Scans installed `SKILL.md` files read-only under `home`.
pub fn scan_installed_skills(home: &Path) -> Vec<(String, String, Option<String>, usize, usize)> {
    let mut raw: Vec<(String, String, Option<String>, usize, usize)> = Vec::new();
    let mut seen_names: HashMap<String, usize> = HashMap::new();

    let mut add_dir = |base: &Path, source: &str, plugin: Option<&str>| {
        let mut files = Vec::new();
        collect_skill_files(base, &mut files);
        files.sort();
        for f in files {
            let Ok(text) = fs::read_to_string(&f) else {
                continue;
            };
            let full_bytes = text.len();
            let (fm_name, desc) = parse_skill_frontmatter(&text);
            let fallback_name = f
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "skill".to_string());
            let name = fm_name.unwrap_or(fallback_name);
            let desc_bytes = desc.len() + name.len() + f.to_string_lossy().len() + 12;
            let dedup_key = format!("{}:{name}", plugin.unwrap_or(source));
            if seen_names.insert(dedup_key, 1).is_none() {
                raw.push((
                    name,
                    source.to_string(),
                    plugin.map(str::to_string),
                    desc_bytes,
                    full_bytes,
                ));
            }
        }
    };

    // 1. Plugin skills: ~/.gemini/config/plugins/<plugin>/skills/
    let plugins_dir = home.join(".gemini").join("config").join("plugins");
    if let Ok(entries) = fs::read_dir(&plugins_dir) {
        let mut plugin_dirs: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        plugin_dirs.sort();
        for pd in plugin_dirs {
            if !pd.is_dir() {
                continue;
            }
            let pname = pd
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let skills_sub = pd.join("skills");
            if skills_sub.is_dir() {
                add_dir(&skills_sub, "plugin", Some(&pname));
            }
        }
    }

    // 2. Global user skills: ~/.gemini/config/skills/
    add_dir(
        &home.join(".gemini").join("config").join("skills"),
        "global",
        None,
    );
    // 3. Agent skills: ~/.agents/skills/
    add_dir(&home.join(".agents").join("skills"), "agent", None);
    // 4. Built-in skills: ~/.gemini/antigravity/builtin/skills/
    add_dir(
        &home
            .join(".gemini")
            .join("antigravity")
            .join("builtin")
            .join("skills"),
        "builtin",
        None,
    );

    raw
}

fn extract_mcp_server(tool_name: &str) -> Option<String> {
    let rest = tool_name.strip_prefix("mcp_")?;
    let (srv, _) = rest.split_once('_')?;
    (!srv.is_empty()).then(|| srv.to_string())
}

/// Builds a complete Skills, Plugins, MCP Servers, Tools & System Prompt report
/// combining exact live RPC `tokenBreakdown` counts with read-only `SKILL.md` scanning.
pub fn build_skills_and_tools_report(
    home: Option<&Path>,
    context: Option<ContextBreakdown>,
    total_turns_basis: u64,
) -> SkillsAndToolsReport {
    let home_buf;
    let home_ref = match home {
        Some(h) => h,
        None => {
            home_buf = default_home();
            &home_buf
        }
    };

    let mut skills_observed_total: Option<u64> = None;
    let mut mcp_index_tokens = 0u64;
    let mut tools: Vec<ContextChild> = Vec::new();
    let mut tools_total = 0u64;
    let mut system_sections: Vec<ContextChild> = Vec::new();
    let mut system_total = 0u64;

    if let Some(ctx) = &context {
        for g in &ctx.groups {
            let gt = g.group_type.as_str();
            let gn = g.name.to_ascii_lowercase();
            if gt == "TOKEN_TYPE_SKILLS" || gn == "skills" {
                skills_observed_total = Some(g.tokens);
            } else if gt == "TOKEN_TYPE_MCP_TOOLS" || gn.contains("mcp") {
                mcp_index_tokens = mcp_index_tokens.saturating_add(g.tokens);
            } else if gt == "TOKEN_TYPE_TOOLS" || gn == "tools" {
                tools_total = g.tokens;
                tools = g.children.clone();
            } else if gt == "TOKEN_TYPE_SYSTEM_PROMPT" || gn.contains("system prompt") {
                system_total = g.tokens;
                system_sections = g.children.clone();
            }
        }
    }

    tools.sort_by_key(|t| std::cmp::Reverse(t.tokens));
    system_sections.sort_by_key(|s| std::cmp::Reverse(s.tokens));

    // Group MCP tool schemas by server name.
    let mut mcp_map: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    for t in &tools {
        if let Some(srv) = extract_mcp_server(&t.name) {
            let entry = mcp_map.entry(srv).or_insert((0, 0));
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(t.tokens);
        }
    }
    let mut mcp_servers: Vec<McpServerCost> = mcp_map
        .into_iter()
        .map(|(server, (tool_count, schema_tokens))| McpServerCost {
            server,
            tool_count,
            schema_tokens,
        })
        .collect();
    mcp_servers.sort_by_key(|m| std::cmp::Reverse(m.schema_tokens));

    // Scan installed SKILL.md files and proportionally scale prompt tokens to observed RPC total.
    let raw_skills = scan_installed_skills(home_ref);
    let raw_desc_sum: usize = raw_skills.iter().map(|s| s.3).sum();
    let skills_total_est =
        skills_observed_total.unwrap_or_else(|| est_tokens_from_bytes(raw_desc_sum));

    let mut skills: Vec<InstalledSkillInfo> = raw_skills
        .into_iter()
        .map(|(name, source, plugin_name, desc_bytes, full_bytes)| {
            let prompt_tokens_est = if raw_desc_sum > 0 {
                ((desc_bytes as f64 / raw_desc_sum as f64) * skills_total_est as f64).round() as u64
            } else {
                est_tokens_from_bytes(desc_bytes)
            };
            let share_pct = if skills_total_est > 0 {
                (prompt_tokens_est as f64 / skills_total_est as f64) * 100.0
            } else {
                0.0
            };
            InstalledSkillInfo {
                name,
                source,
                plugin_name,
                description_bytes: desc_bytes,
                full_bytes,
                prompt_tokens_est,
                full_tokens_est: est_tokens_from_bytes(full_bytes),
                all_sessions_tokens_est: prompt_tokens_est.saturating_mul(total_turns_basis),
                share_pct,
            }
        })
        .collect();
    skills.sort_by_key(|s| std::cmp::Reverse(s.prompt_tokens_est));

    // Per-plugin rollup (skills + matching MCP tool schemas).
    let mut plugin_map: BTreeMap<String, PluginCost> = BTreeMap::new();
    for s in &skills {
        if let Some(pname) = &s.plugin_name {
            let entry = plugin_map
                .entry(pname.clone())
                .or_insert_with(|| PluginCost {
                    plugin: pname.clone(),
                    skill_count: 0,
                    skill_tokens_est: 0,
                    skill_all_sessions_est: 0,
                    mcp_tokens: 0,
                    total_per_turn: 0,
                });
            entry.skill_count += 1;
            entry.skill_tokens_est = entry.skill_tokens_est.saturating_add(s.prompt_tokens_est);
            entry.skill_all_sessions_est = entry
                .skill_all_sessions_est
                .saturating_add(s.all_sessions_tokens_est);
        }
    }
    for m in &mcp_servers {
        let matched = plugin_map
            .keys()
            .find(|k| m.server.starts_with(k.as_str()) || k.starts_with(&m.server))
            .cloned();
        let key = matched.unwrap_or_else(|| m.server.clone());
        let entry = plugin_map.entry(key.clone()).or_insert_with(|| PluginCost {
            plugin: key,
            skill_count: 0,
            skill_tokens_est: 0,
            skill_all_sessions_est: 0,
            mcp_tokens: 0,
            total_per_turn: 0,
        });
        entry.mcp_tokens = entry.mcp_tokens.saturating_add(m.schema_tokens);
    }
    let mut plugins: Vec<PluginCost> = plugin_map
        .into_values()
        .map(|mut p| {
            p.total_per_turn = p.skill_tokens_est.saturating_add(p.mcp_tokens);
            p
        })
        .collect();
    plugins.sort_by_key(|p| std::cmp::Reverse(p.total_per_turn));

    SkillsAndToolsReport {
        skills_observed_total,
        skills_total_est,
        total_turns_basis,
        skills,
        mcp_index_tokens,
        mcp_servers,
        tools,
        tools_total,
        system_sections,
        system_total,
        plugins,
        context,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_rpc::ContextGroup;
    use tempfile::TempDir;

    #[test]
    fn parses_frontmatter_scans_skills_and_groups_mcp_tools() {
        let (name, desc) = parse_skill_frontmatter(
            "---\nname: my-skill\ndescription: >-\n  First line\n  second line\n---\n# Body\n",
        );
        assert_eq!(name.as_deref(), Some("my-skill"));
        assert_eq!(desc, "First line second line");

        let dir = TempDir::new().expect("tempdir");
        let p_skill = dir.path().join(".gemini/config/plugins/demo/skills/alpha");
        let g_skill = dir.path().join(".gemini/config/skills/beta");
        fs::create_dir_all(&p_skill).expect("mkdir");
        fs::create_dir_all(&g_skill).expect("mkdir");
        fs::write(
            p_skill.join("SKILL.md"),
            "---\nname: alpha\ndescription: Short desc\n---\nBody text here.\n",
        )
        .expect("write");
        fs::write(
            g_skill.join("SKILL.md"),
            "---\nname: beta\ndescription: A much longer description for testing proportional token allocation across installed skills.\n---\nMore body.\n",
        )
        .expect("write");

        let ctx = ContextBreakdown {
            cascade_id: "c1".into(),
            total_tokens: 2000,
            max_context_tokens: Some(100_000),
            estimated_tokens_used: Some(2000),
            truncation_reason: None,
            groups: vec![
                ContextGroup {
                    name: "Skills".into(),
                    group_type: "TOKEN_TYPE_SKILLS".into(),
                    tokens: 1000,
                    children: vec![],
                },
                ContextGroup {
                    name: "Tools".into(),
                    group_type: "TOKEN_TYPE_TOOLS".into(),
                    tokens: 900,
                    children: vec![
                        ContextChild {
                            name: "mcp_demo_search".into(),
                            tokens: 600,
                        },
                        ContextChild {
                            name: "run_command".into(),
                            tokens: 300,
                        },
                    ],
                },
                ContextGroup {
                    name: "Mcp Tools".into(),
                    group_type: "TOKEN_TYPE_MCP_TOOLS".into(),
                    tokens: 100,
                    children: vec![],
                },
            ],
            growth: vec![],
        };

        let rep = build_skills_and_tools_report(Some(dir.path()), Some(ctx), 10);
        assert_eq!(rep.skills_observed_total, Some(1000));
        assert_eq!(rep.skills.len(), 2);
        assert_eq!(rep.skills[0].name, "beta");
        assert!(rep.skills[0].prompt_tokens_est > rep.skills[1].prompt_tokens_est);
        assert_eq!(
            rep.skills[0].all_sessions_tokens_est,
            rep.skills[0].prompt_tokens_est * 10
        );
        assert_eq!(rep.mcp_servers.len(), 1);
        assert_eq!(rep.mcp_servers[0].server, "demo");
        assert_eq!(rep.mcp_servers[0].schema_tokens, 600);
        assert_eq!(rep.plugins.len(), 1);
        assert_eq!(rep.plugins[0].plugin, "demo");
        assert_eq!(rep.plugins[0].mcp_tokens, 600);
    }
}

use std::path::{Path, PathBuf};

use agy_core::atomic_write_bytes;
use anyhow::{Context, Result};

const PLUGIN_JSON: &str = include_str!("../../../plugin/plugin.json");
const MCP_CONFIG_JSON: &str = include_str!("../../../plugin/mcp_config.json");
const SIDECAR_JSON: &str = include_str!("../../../plugin/sidecars/observer/sidecar.json");
const LOGO_SVG: &str = include_str!("../../../plugin/assets/logo.svg");

fn default_plugin_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".gemini")
        .join("config")
        .join("plugins")
        .join("agy-observer")
}

fn bin_filename() -> &'static str {
    if cfg!(windows) {
        "agy-observer.exe"
    } else {
        "agy-observer"
    }
}

fn json_escape_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let escaped = serde_json::to_string(raw.as_ref()).unwrap_or_else(|_| format!("\"{raw}\""));
    escaped
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw.as_ref())
        .to_string()
}

fn render_platform_manifests(target: &Path) -> (String, String) {
    let exe_abs = target.join("bin").join(bin_filename());
    let exe_esc = json_escape_path(&exe_abs);
    // Antigravity expands `${PLUGIN_ROOT}` / `${PLUGIN_DATA}` in `args`, NOT `command`.
    // Write the resolved absolute binary path into `command` so fork/exec works on every OS.
    let mcp_cfg = MCP_CONFIG_JSON.replace("${PLUGIN_ROOT}/bin/agy-observer", &exe_esc);
    let sidecar_cfg = SIDECAR_JSON.replace("../../bin/agy-observer", &exe_esc);
    (mcp_cfg, sidecar_cfg)
}

pub fn run_install_plugin(dir_override: Option<&Path>, uninstall: bool) -> Result<()> {
    let target = dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_plugin_dir);
    let bin_name = bin_filename();

    if uninstall {
        let files = [
            target.join("plugin.json"),
            target.join("mcp_config.json"),
            target
                .join("sidecars")
                .join("observer")
                .join("sidecar.json"),
            target.join("assets").join("logo.svg"),
            target.join("bin").join(bin_name),
        ];
        for f in &files {
            if f.exists() {
                let _ = std::fs::remove_file(f);
            }
        }
        // Clean up empty subdirectories best-effort (never touches config.json or observer.db).
        let _ = std::fs::remove_dir(target.join("sidecars").join("observer"));
        let _ = std::fs::remove_dir(target.join("sidecars"));
        let _ = std::fs::remove_dir(target.join("assets"));
        let _ = std::fs::remove_dir(target.join("bin"));
        let _ = std::fs::remove_dir(&target);
        println!(
            "Uninstalled AGY Observer plugin files from {}",
            target.display()
        );
        return Ok(());
    }

    let (mcp_cfg, sidecar_cfg) = render_platform_manifests(&target);
    atomic_write_bytes(&target.join("plugin.json"), PLUGIN_JSON.as_bytes())?;
    atomic_write_bytes(&target.join("mcp_config.json"), mcp_cfg.as_bytes())?;
    atomic_write_bytes(
        &target
            .join("sidecars")
            .join("observer")
            .join("sidecar.json"),
        sidecar_cfg.as_bytes(),
    )?;
    atomic_write_bytes(&target.join("assets").join("logo.svg"), LOGO_SVG.as_bytes())?;

    let exe_src =
        std::env::current_exe().context("failed to locate current agy-observer binary")?;
    let exe_bytes = std::fs::read(&exe_src)
        .with_context(|| format!("failed to read binary {}", exe_src.display()))?;
    let exe_dst = target.join("bin").join(bin_name);
    atomic_write_bytes(&exe_dst, &exe_bytes)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&exe_dst)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&exe_dst, perms)?;
    }

    println!("Installed AGY Observer plugin to {}", target.display());
    println!("  - plugin.json");
    println!("  - mcp_config.json");
    println!("  - sidecars/observer/sidecar.json");
    println!("  - assets/logo.svg");
    println!("  - bin/{bin_name}");
    println!("\nManage or enable it at: [agy-observer](customization://agy-observer)");
    Ok(())
}

/// Refreshes the installed plugin bundle binary and manifests if the plugin is
/// already installed, without touching `config.json` or `observer.db`.
pub fn refresh_installed_plugin_binary(exe_bytes: &[u8]) -> Result<()> {
    let target = default_plugin_dir();
    if !target.join("plugin.json").exists() {
        return Ok(());
    }
    let bin_name = bin_filename();
    let (mcp_cfg, sidecar_cfg) = render_platform_manifests(&target);
    atomic_write_bytes(&target.join("plugin.json"), PLUGIN_JSON.as_bytes())?;
    atomic_write_bytes(&target.join("mcp_config.json"), mcp_cfg.as_bytes())?;
    atomic_write_bytes(
        &target
            .join("sidecars")
            .join("observer")
            .join("sidecar.json"),
        sidecar_cfg.as_bytes(),
    )?;
    atomic_write_bytes(&target.join("assets").join("logo.svg"), LOGO_SVG.as_bytes())?;
    let exe_dst = target.join("bin").join(bin_name);
    atomic_write_bytes(&exe_dst, exe_bytes)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&exe_dst)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&exe_dst, perms)?;
    }

    println!("Refreshed installed plugin at {}", target.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use tempfile::TempDir;

    #[test]
    fn install_and_uninstall_plugin_bundle() {
        let dir = TempDir::new().expect("tempdir");
        let target = dir.path().join("agy-observer");

        run_install_plugin(Some(&target), false).expect("install");

        let plugin_txt =
            std::fs::read_to_string(target.join("plugin.json")).expect("read plugin.json");
        let plugin_v: Value = serde_json::from_str(&plugin_txt).expect("parse plugin.json");
        assert_eq!(plugin_v["name"], "agy-observer");
        assert_eq!(plugin_v["logo"], "assets/logo.svg");
        assert_eq!(
            plugin_v["suggestedPrompts"]
                .as_array()
                .expect("prompts")
                .len(),
            3
        );

        // Verify only allowed top-level plugin.json fields are present.
        let allowed = [
            "name",
            "description",
            "logo",
            "suggestedPrompts",
            "displayName",
            "version",
            "author",
            "homepage",
            "repository",
            "disabled",
        ];
        for k in plugin_v.as_object().expect("obj").keys() {
            assert!(
                allowed.contains(&k.as_str()),
                "unexpected plugin.json key: {k}"
            );
        }

        let mcp_txt =
            std::fs::read_to_string(target.join("mcp_config.json")).expect("read mcp_config");
        let mcp_v: Value = serde_json::from_str(&mcp_txt).expect("parse mcp_config");
        let cmd = mcp_v["mcpServers"]["observer"]["command"]
            .as_str()
            .expect("mcp command str");
        assert!(
            !cmd.contains("${PLUGIN_ROOT}"),
            "command must be resolved absolute path, got {cmd}"
        );
        assert!(cmd.ends_with(bin_filename()), "unexpected command: {cmd}");

        let sc_txt = std::fs::read_to_string(
            target
                .join("sidecars")
                .join("observer")
                .join("sidecar.json"),
        )
        .expect("read sidecar.json");
        let sc_v: Value = serde_json::from_str(&sc_txt).expect("parse sidecar.json");
        let sc_cmd = sc_v["command"].as_str().expect("sidecar command str");
        assert!(
            sc_cmd.ends_with(bin_filename()),
            "unexpected sidecar command: {sc_cmd}"
        );
        assert_eq!(sc_v["has_web_ui"], true);
        assert_eq!(
            sc_v["ui_config"]["views"][0]["entrypoint"],
            "SIDECAR_UI_ENTRYPOINT_AUX_PANE"
        );

        assert!(target.join("assets").join("logo.svg").is_file());
        assert!(target.join("bin").join(bin_filename()).is_file());

        run_install_plugin(Some(&target), true).expect("uninstall");
        assert!(!target.join("plugin.json").exists());
        assert!(!target.join("bin").join(bin_filename()).exists());
    }
}

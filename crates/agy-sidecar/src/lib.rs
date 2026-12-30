pub mod delta;
pub mod lease;
pub mod server;
pub mod skills;
pub mod snapshot;

pub use delta::{StepDelta, StepItem, apply_step_delta, compute_step_delta, hash_steps_revision};
pub use lease::{
    LEASE_FILENAME, LEASE_TTL_MS, LeaseRecord, is_sidecar_lease_active, read_lease, remove_lease,
    write_lease,
};
pub use server::{
    MAX_ACTIVE_CONNECTIONS, MAX_REQUEST_BYTES, SidecarConfig, ct_eq, is_loopback_host,
    load_ui_html, run_server,
};
pub use skills::{
    InstalledSkillInfo, McpServerCost, PluginCost, SkillsAndToolsReport,
    build_skills_and_tools_report, parse_skill_frontmatter, scan_installed_skills,
};
pub use snapshot::{SnapshotParams, build_dashboard_snapshot, refresh_store_and_quota};

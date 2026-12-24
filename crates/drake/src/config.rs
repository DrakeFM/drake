mod includes;
use crate::core::ShelfAfter;
pub(crate) use includes::WatchDirectory;

use std::collections::BTreeMap;
use std::path::PathBuf;

pub const THEME_VARS: [&str; 10] = [
    "bg",
    "bg-raised",
    "bg-selected",
    "fg",
    "fg-dim",
    "fg-on-accent",
    "accent",
    "danger",
    "warn",
    "border",
];

const DEFAULT_THEME_TOML: &str = include_str!("../themes/dark.toml");

pub const DEFAULT_PRESET: &str = "dark";

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub(crate) watches: Vec<WatchDirectory>,
    pub theme: BTreeMap<String, String>,
    pub view: ViewSection,
    pub columns: ColumnsSection,
    pub jobs_bar: JobsBarSection,
    pub jobs: JobsSection,
    pub shelf: ShelfSection,
    pub preview: PreviewSection,
    pub git: GitSection,
    pub timeouts: TimeoutsSection,
    pub typing: TypingSection,
    pub status: StatusSection,
    pub flat: FlatSection,
    pub thumbnails: ThumbnailsSection,
    pub sidebar: SidebarSection,
    pub selection: SelectionSection,
    pub drake: DrakeSection,
    pub search: SearchSection,
    pub recursive: RecursiveSection,
    pub zoxide: ZoxideSection,
    pub tabs: TabsSection,
    pub bindings: toml::Table,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct TimeoutsSection {
    pub stat_ms: u64,
    pub probe_ms: u64,
    pub mutate_ms: u64,
    pub content_io_ms: u64,
    pub tool_ms: u64,
    pub thumbnail_ms: u64,
    pub video_thumbnail_ms: u64,
    pub preview_ms: u64,
}

impl Default for TimeoutsSection {
    fn default() -> Self {
        Self {
            stat_ms: crate::ops::deadlines::DEFAULT_STAT_MS,
            probe_ms: crate::ops::deadlines::DEFAULT_PROBE_MS,
            mutate_ms: crate::ops::deadlines::DEFAULT_MUTATE_MS,
            content_io_ms: 2000,
            tool_ms: 5000,
            thumbnail_ms: 5000,
            video_thumbnail_ms: 10000,
            preview_ms: 10000,
        }
    }
}

impl TimeoutsSection {
    pub fn stat(&self) -> std::time::Duration {
        ms(self.stat_ms)
    }
    pub fn probe(&self) -> std::time::Duration {
        ms(self.probe_ms)
    }
    pub fn mutate(&self) -> std::time::Duration {
        ms(self.mutate_ms)
    }
    pub fn content_io(&self) -> std::time::Duration {
        ms(self.content_io_ms)
    }
    pub fn tool(&self) -> std::time::Duration {
        ms(self.tool_ms)
    }
    pub fn thumbnail(&self) -> std::time::Duration {
        ms(self.thumbnail_ms)
    }
    pub fn video_thumbnail(&self) -> std::time::Duration {
        ms(self.video_thumbnail_ms)
    }
    pub fn preview(&self) -> std::time::Duration {
        ms(self.preview_ms)
    }
}

fn ms(value: u64) -> std::time::Duration {
    std::time::Duration::from_millis(value)
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct TypingSection {
    pub type_ahead_ms: u64,
    pub type_ahead_miss_ms: u64,
}

impl Default for TypingSection {
    fn default() -> Self {
        Self {
            type_ahead_ms: 800,
            type_ahead_miss_ms: 300,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct StatusSection {
    pub message_secs: u64,
    pub visible_symbol: String,
    pub hidden_symbol: String,
}

impl Default for StatusSection {
    fn default() -> Self {
        Self {
            message_secs: 6,
            visible_symbol: "visible".into(),
            hidden_symbol: "hidden".into(),
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct FlatSection {
    pub max_entries: usize,
}

impl Default for FlatSection {
    fn default() -> Self {
        Self {
            max_entries: 50_000,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct RecursiveSection {
    #[serde(rename = "match")]
    pub match_mode: String,
    pub max_entries: usize,
}

impl Default for RecursiveSection {
    fn default() -> Self {
        Self {
            match_mode: "mixed".into(),
            max_entries: 200_000,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct ZoxideSection {
    pub query: bool,
    pub add: bool,
}

impl Default for ZoxideSection {
    fn default() -> Self {
        Self {
            query: true,
            add: false,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct TabsSection {
    pub always_show_strip: bool,
    /// `drake` without a path brings back the panes and tabs of the last
    /// window closed.
    pub restore: bool,
}

impl Default for TabsSection {
    fn default() -> Self {
        Self {
            always_show_strip: false,
            restore: true,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct SidebarSection {
    pub min_file_view_px: i32,
}

impl Default for SidebarSection {
    fn default() -> Self {
        Self {
            min_file_view_px: 250,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct DrakeSection {
    pub mode: String,
}

impl Default for DrakeSection {
    fn default() -> Self {
        Self {
            mode: "shallow".into(),
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct SearchSection {
    pub end_on_focus_leave: bool,
    pub case: String,
}

impl Default for SearchSection {
    fn default() -> Self {
        Self {
            end_on_focus_leave: true,
            case: "smart".into(),
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct SelectionSection {
    pub additive_bulk: bool,
}

impl Default for SelectionSection {
    fn default() -> Self {
        Self {
            additive_bulk: true,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct ThumbnailsSection {
    pub cell_px: u32,
    pub cache_entries: usize,
}

impl Default for ThumbnailsSection {
    fn default() -> Self {
        Self {
            cell_px: 64,
            cache_entries: 128,
        }
    }
}

fn validate(c: &mut Config, warnings: &mut Vec<String>) {
    fn clamp<T: PartialOrd + Copy + std::fmt::Display>(
        value: &mut T,
        min: T,
        max: T,
        key: &str,
        warnings: &mut Vec<String>,
    ) {
        let clamped = if *value < min {
            min
        } else if *value > max {
            max
        } else {
            *value
        };
        if clamped != *value {
            warnings.push(crate::strings::msg_config_value_clamped(
                key, *value, clamped,
            ));
            *value = clamped;
        }
    }
    let t = &mut c.timeouts;
    for (value, key) in [
        (&mut t.stat_ms, "timeouts.stat_ms"),
        (&mut t.probe_ms, "timeouts.probe_ms"),
        (&mut t.mutate_ms, "timeouts.mutate_ms"),
        (&mut t.content_io_ms, "timeouts.content_io_ms"),
        (&mut t.tool_ms, "timeouts.tool_ms"),
        (&mut t.thumbnail_ms, "timeouts.thumbnail_ms"),
        (&mut t.video_thumbnail_ms, "timeouts.video_thumbnail_ms"),
        (&mut t.preview_ms, "timeouts.preview_ms"),
    ] {
        clamp(value, 100, 600_000, key, warnings);
    }
    clamp(
        &mut c.jobs_bar.job_grace_ms,
        0,
        60_000,
        "jobs_bar.job_grace_ms",
        warnings,
    );
    clamp(
        &mut c.jobs_bar.effect_grace_ms,
        0,
        60_000,
        "jobs_bar.effect_grace_ms",
        warnings,
    );
    // The upper bound keeps `Instant + grace` representable.
    clamp(
        &mut c.jobs.shutdown_grace_secs,
        0,
        3600,
        "jobs.shutdown_grace_secs",
        warnings,
    );
    clamp(
        &mut c.typing.type_ahead_ms,
        100,
        10_000,
        "typing.type_ahead_ms",
        warnings,
    );
    clamp(
        &mut c.typing.type_ahead_miss_ms,
        50,
        10_000,
        "typing.type_ahead_miss_ms",
        warnings,
    );
    clamp(
        &mut c.status.message_secs,
        1,
        600,
        "status.message_secs",
        warnings,
    );
    clamp(
        &mut c.flat.max_entries,
        100,
        10_000_000,
        "flat.max_entries",
        warnings,
    );
    clamp(
        &mut c.sidebar.min_file_view_px,
        0,
        10_000,
        "sidebar.min_file_view_px",
        warnings,
    );
    clamp(
        &mut c.thumbnails.cell_px,
        32,
        512,
        "thumbnails.cell_px",
        warnings,
    );
    clamp(
        &mut c.thumbnails.cache_entries,
        8,
        10_000,
        "thumbnails.cache_entries",
        warnings,
    );
    clamp(
        &mut c.preview.max_text_lines,
        10,
        1_000_000,
        "preview.max_text_lines",
        warnings,
    );
    clamp(
        &mut c.preview.max_text_kib,
        16,
        1_048_576,
        "preview.max_text_kib",
        warnings,
    );
    if crate::core::binding::DRAKE.mode(&c.drake.mode).is_none() {
        let fallback = DrakeSection::default().mode;
        warnings.push(crate::strings::msg_config_unknown_mode(
            &c.drake.mode,
            &fallback,
        ));
        c.drake.mode = fallback;
    }
    clamp(
        &mut c.recursive.max_entries,
        100,
        10_000_000,
        "recursive.max_entries",
        warnings,
    );
    if crate::core::recursive_search::term::CaseRule::from_config(&c.search.case).is_none() {
        let fallback = SearchSection::default().case;
        warnings.push(crate::strings::msg_config_unknown_search_case(
            &c.search.case,
            &fallback,
        ));
        c.search.case = fallback;
    }
    if crate::core::recursive_search::matching::MatchMode::from_config(&c.recursive.match_mode)
        .is_none()
    {
        let fallback = RecursiveSection::default().match_mode;
        warnings.push(crate::strings::msg_config_unknown_recursive_match(
            &c.recursive.match_mode,
            &fallback,
        ));
        c.recursive.match_mode = fallback;
    }
}

pub fn search_case() -> crate::core::recursive_search::term::CaseRule {
    use crate::core::recursive_search::term::CaseRule;
    CaseRule::from_config(&get().search.case).unwrap_or(CaseRule::Smart)
}

pub fn recursive_match_mode() -> crate::core::recursive_search::matching::MatchMode {
    use crate::core::recursive_search::matching::MatchMode;
    MatchMode::from_config(&get().recursive.match_mode).unwrap_or(MatchMode::Mixed)
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct ViewSection {
    pub folders_first: bool,
    pub collapse_link_loops: bool,
    pub density: Density,
}

impl Default for ViewSection {
    fn default() -> Self {
        Self {
            folders_first: true,
            collapse_link_loops: true,
            density: Density::Normal,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    Compact,
    #[default]
    Normal,
    Wide,
}

impl Density {
    pub fn css_class(self) -> Option<&'static str> {
        match self {
            Density::Compact => Some("density-compact"),
            Density::Normal => None,
            Density::Wide => Some("density-wide"),
        }
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct ColumnsSection {
    pub order: Option<Vec<String>>,
    pub raw_types: bool,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct JobsBarSection {
    pub hide: Vec<String>,
    pub job_grace_ms: u64,
    pub effect_grace_ms: u64,
}

impl Default for JobsBarSection {
    fn default() -> Self {
        Self {
            hide: Vec::new(),
            job_grace_ms: 250,
            effect_grace_ms: 600,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct JobsSection {
    pub shutdown_grace_secs: u64,
}

impl Default for JobsSection {
    fn default() -> Self {
        Self {
            shutdown_grace_secs: 30,
        }
    }
}

impl JobsSection {
    pub fn shutdown_grace(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.shutdown_grace_secs)
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct ShelfSection {
    pub after: Option<ShelfAfter>,
    pub after_copy: Option<ShelfAfter>,
    pub after_move: Option<ShelfAfter>,
    pub undo_restore: ShelfUndo,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct PreviewSection {
    pub line_numbers: bool,
    /// A clicked link to anything but a local file opens with the system
    /// handler; off, such a click is refused.
    pub external_links: bool,
    pub max_text_lines: usize,
    pub max_text_kib: usize,
}

impl Default for PreviewSection {
    fn default() -> Self {
        Self {
            line_numbers: false,
            external_links: false,
            max_text_lines: 2000,
            max_text_kib: 2048,
        }
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct GitSection {
    pub symbols: GitSymbolsSection,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct GitSymbolsSection {
    pub staged: Option<String>,
    pub modified: Option<String>,
    pub deleted: Option<String>,
    pub untracked: Option<String>,
    pub renamed: Option<String>,
    pub conflict: Option<String>,
    pub clean: Option<String>,
}

static CONFIG: std::sync::RwLock<Option<std::sync::Arc<Config>>> = std::sync::RwLock::new(None);

pub fn get() -> std::sync::Arc<Config> {
    CONFIG
        .read()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_else(|| std::sync::Arc::new(Config::default()))
}

pub fn set(config: Config) {
    crate::ops::deadlines::set(crate::ops::deadlines::Deadlines {
        stat: config.timeouts.stat(),
        probe: config.timeouts.probe(),
        mutate: config.timeouts.mutate(),
    });
    if let Ok(mut slot) = CONFIG.write() {
        *slot = Some(std::sync::Arc::new(config));
    }
}

pub fn load() -> (Config, Vec<String>) {
    if let Some(path) = config_path() {
        load_path(&path)
    } else {
        let mut warnings = Vec::new();
        let theme = resolve_theme(&ThemeSection::default(), &mut warnings).vars;
        (
            Config {
                theme,
                ..Config::default()
            },
            warnings,
        )
    }
}

pub(crate) fn load_path(path: &std::path::Path) -> (Config, Vec<String>) {
    let mut warnings = Vec::new();
    let loaded = includes::load(path, &mut warnings);
    let (mut config, theme) = parse_table(&loaded.table, &mut warnings);
    config.watches = loaded.watches;
    config.theme = resolve_theme(&theme, &mut warnings).vars;
    (config, warnings)
}

#[cfg(test)]
fn parse(text: &str, warnings: &mut Vec<String>) -> (Config, ThemeSection) {
    let text = dedupe_toml_keys(text, "drake.toml", warnings);
    let table: toml::Table = match text.parse() {
        Ok(t) => t,
        Err(e) => {
            warnings.push(crate::strings::msg_config_invalid(e));
            return (Config::default(), ThemeSection::default());
        }
    };
    parse_table(&table, warnings)
}

fn parse_table(table: &toml::Table, warnings: &mut Vec<String>) -> (Config, ThemeSection) {
    let mut config = Config {
        watches: Vec::new(),
        theme: BTreeMap::new(),
        view: section(table, "view", warnings),
        columns: section(table, "columns", warnings),
        jobs_bar: section(table, "jobs_bar", warnings),
        jobs: section(table, "jobs", warnings),
        shelf: section(table, "shelf", warnings),
        preview: section(table, "preview", warnings),
        git: section(table, "git", warnings),
        timeouts: section(table, "timeouts", warnings),
        typing: section(table, "typing", warnings),
        status: section(table, "status", warnings),
        flat: section(table, "flat", warnings),
        thumbnails: section(table, "thumbnails", warnings),
        sidebar: section(table, "sidebar", warnings),
        selection: section(table, "selection", warnings),
        drake: section(table, "drake", warnings),
        search: section(table, "search", warnings),
        recursive: section(table, "recursive", warnings),
        zoxide: section(table, "zoxide", warnings),
        tabs: section(table, "tabs", warnings),
        bindings: match table.get("bindings") {
            None => toml::Table::new(),
            Some(toml::Value::Table(t)) => t.clone(),
            Some(_) => {
                warnings.push(crate::strings::msg_config_section_invalid(
                    "bindings",
                    "not a table",
                ));
                toml::Table::new()
            }
        },
    };
    if table.contains_key("keys") {
        warnings.push(crate::strings::MSG_KEYS_REPLACED.to_string());
    }
    validate(&mut config, warnings);
    (config, section(table, "theme", warnings))
}

fn section<T: serde::de::DeserializeOwned + Default>(
    table: &toml::Table,
    name: &str,
    warnings: &mut Vec<String>,
) -> T {
    match table.get(name) {
        None => T::default(),
        Some(value) => value.clone().try_into().unwrap_or_else(|e| {
            warnings.push(crate::strings::msg_config_section_invalid(name, e));
            T::default()
        }),
    }
}

#[derive(serde::Deserialize, Default)]
struct ThemeSection {
    preset: Option<String>,
    #[serde(flatten)]
    overrides: BTreeMap<String, toml::Value>,
}

pub struct ResolvedTheme {
    pub vars: BTreeMap<String, String>,
}

static ACTIVE_THEME: std::sync::RwLock<Option<std::sync::Arc<BTreeMap<String, String>>>> =
    std::sync::RwLock::new(None);

pub fn set_active_theme(vars: &BTreeMap<String, String>) {
    if let Ok(mut slot) = ACTIVE_THEME.write() {
        *slot = Some(std::sync::Arc::new(vars.clone()));
    }
}

pub fn active_theme_vars() -> std::sync::Arc<BTreeMap<String, String>> {
    if let Some(vars) = ACTIVE_THEME.read().ok().and_then(|s| s.clone()) {
        return vars;
    }
    std::sync::Arc::new(get().theme.clone())
}

/// Drake's configuration folder: `$XDG_CONFIG_HOME/drake`, or `$HOME/.config/drake`
/// when `XDG_CONFIG_HOME` is unset or relative.
pub fn config_dir() -> Option<PathBuf> {
    let xdg = xdg::BaseDirectories::with_prefix("drake").ok()?;
    Some(xdg.get_config_home())
}

pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("drake.toml"))
}

/// The favourites (bookmarks) file, beside `drake.toml`.
pub fn bookmarks_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("bookmarks"))
}

pub fn load_column_order() -> Option<Vec<String>> {
    get().columns.order.clone()
}

pub fn load_folders_first() -> bool {
    get().view.folders_first
}

pub fn shelf_after(is_move: bool) -> ShelfAfter {
    get().shelf.after_for(is_move)
}

impl ShelfSection {
    fn after_for(&self, is_move: bool) -> ShelfAfter {
        let specific = if is_move {
            self.after_move
        } else {
            self.after_copy
        };
        specific.or(self.after).unwrap_or(ShelfAfter::Clear)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShelfUndo {
    #[default]
    Add,
    Ask,
    Leave,
}

pub fn shelf_undo() -> ShelfUndo {
    get().shelf.undo_restore
}

pub fn effect_kind_hidden(kind: crate::core::effect::EffectKind) -> bool {
    get()
        .jobs_bar
        .hide
        .iter()
        .filter_map(|t| crate::core::effect::EffectKind::from_config_token(t))
        .any(|k| k == kind)
}

pub fn themes_dir() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("themes"))
}

/// A preset is a file stem in the themes folder: no separator, no leading dot.
fn preset_name_ok(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.'))
}

/// A theme value is written into CSS as one declaration's value: nothing in it
/// may end the declaration, open a comment or a block, or leave a `<style>`.
fn css_value_ok(value: &str) -> bool {
    !value.trim().is_empty()
        && !value.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    ';' | '{' | '}' | '<' | '>' | '\\' | '"' | '\'' | '/' | '!'
                )
        })
}

fn theme_path(name: &str) -> Option<PathBuf> {
    if !preset_name_ok(name) {
        return None;
    }
    let p = themes_dir()?.join(format!("{name}.toml"));
    p.is_file().then_some(p)
}

pub fn list_themes() -> Vec<String> {
    let mut names: Vec<String> = themes_dir()
        .and_then(|d| std::fs::read_dir(d).ok())
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| {
            let p = e.path();
            (p.extension()?.to_str()? == "toml")
                .then(|| p.file_stem()?.to_str().map(str::to_string))
                .flatten()
        })
        .filter(|name| preset_name_ok(name))
        .collect();
    if !names.iter().any(|n| n == DEFAULT_PRESET) {
        names.push(DEFAULT_PRESET.to_string());
    }
    names.sort();
    names.dedup();
    names
}

fn resolve_theme(theme: &ThemeSection, warnings: &mut Vec<String>) -> ResolvedTheme {
    let preset = theme.preset.as_deref().unwrap_or(DEFAULT_PRESET);

    let theme_text: String = match theme_path(preset) {
        Some(p) => match std::fs::read_to_string(&p) {
            Ok(t) => t,
            Err(e) => {
                warnings.push(crate::strings::msg_theme_unreadable(preset, &p, e));
                default_theme_text(preset, warnings)
            }
        },
        None => default_theme_text(preset, warnings),
    };

    let theme_text = dedupe_toml_keys(&theme_text, &format!("theme '{preset}'"), warnings);
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    match toml::from_str::<BTreeMap<String, toml::Value>>(&theme_text) {
        Ok(map) => {
            for (k, v) in map {
                if !THEME_VARS.contains(&k.as_str()) {
                    warnings.push(crate::strings::msg_theme_unknown_var(preset, &k));
                    continue;
                }
                match v.as_str() {
                    Some(s) if css_value_ok(s) => {
                        vars.insert(k, s.to_string());
                    }
                    Some(_) => warnings.push(crate::strings::msg_theme_var_unsafe(preset, &k)),
                    None => warnings.push(crate::strings::msg_theme_var_not_string(preset, &k)),
                }
            }
        }
        Err(e) => warnings.push(crate::strings::msg_theme_parse_failed(preset, e)),
    }

    let dark: BTreeMap<String, String> =
        toml::from_str::<BTreeMap<String, toml::Value>>(DEFAULT_THEME_TOML)
            .expect("built-in dark theme must parse")
            .into_iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string())))
            .collect();
    for role in THEME_VARS {
        if !vars.contains_key(role) {
            if let Some(v) = dark.get(role) {
                warnings.push(crate::strings::msg_theme_var_missing(preset, role));
                vars.insert(role.to_string(), v.clone());
            }
        }
    }

    for (k, v) in &theme.overrides {
        if !THEME_VARS.contains(&k.as_str()) {
            warnings.push(crate::strings::msg_config_unknown_theme_key(k));
            continue;
        }
        match v.as_str() {
            Some(s) if css_value_ok(s) => {
                vars.insert(k.clone(), s.to_string());
            }
            Some(_) => warnings.push(crate::strings::msg_config_theme_key_unsafe(k)),
            None => warnings.push(crate::strings::msg_config_theme_key_not_string(k)),
        }
    }

    derive_shades(&mut vars);

    ResolvedTheme { vars }
}

fn default_theme_text(preset: &str, warnings: &mut Vec<String>) -> String {
    if preset != DEFAULT_PRESET {
        let known = list_themes().join(", ");
        warnings.push(crate::strings::msg_theme_unknown_preset(
            preset,
            &known,
            DEFAULT_PRESET,
        ));
    }
    DEFAULT_THEME_TOML.to_string()
}

fn derive_shades(vars: &mut BTreeMap<String, String>) {
    let get = |vars: &BTreeMap<String, String>, k: &str| vars.get(k).cloned().unwrap_or_default();
    let bg = get(vars, "bg");
    let bg_raised = get(vars, "bg-raised");
    let bg_selected = get(vars, "bg-selected");
    let fg = get(vars, "fg");
    let fg_dim = get(vars, "fg-dim");
    let accent = get(vars, "accent");
    let bg_popover = mix(&bg, &fg, 0.08);

    let derived = [
        (
            "line",
            chrome_line(&get(vars, "border"), &bg, &bg_raised, &fg),
        ),
        ("bg-hover", mix(&bg, &bg_selected, 0.75)),
        ("bg-raised-hover", mix(&bg_raised, &fg, 0.25)),
        // A slider's track: it stands out from both bg and bg-raised in
        // every preset, which bg-raised-hover does not on solarized-light.
        ("track", mix(&bg_raised, &fg, 0.35)),
        ("bg-text-selection", mix(&bg, &bg_selected, 0.5)),
        ("bg-faint", mix(&bg, &fg, 0.06)),
        ("accent-rubber", rgba(&accent, 0.2)),
        ("bg-popover", bg_popover.clone()),
        ("bg-popover-hover", mix(&bg_popover, &fg, 0.08)),
        ("danger-hover", mix(&bg_popover, &get(vars, "danger"), 0.25)),
        ("fg-muted", mix(&fg, &fg_dim, 0.4)),
        ("fg-disabled", mix(&fg_dim, &bg, 0.15)),
        ("accent-hover", mix(&accent, &bg, 0.15)),
        ("on-danger", contrast_fg(&get(vars, "danger"))),
        ("focus-ring", fg.clone()),
    ];
    for (k, v) in derived {
        vars.insert(k.to_string(), v);
    }
}

fn dedupe_toml_keys(text: &str, label: &str, warnings: &mut Vec<String>) -> String {
    fn key_of(line: &str) -> Option<&str> {
        let t = line.trim_start();
        if t.starts_with('#') || t.starts_with('[') {
            return None;
        }
        let (key, _) = t.split_once('=')?;
        let key = key.trim();
        (!key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .then_some(key)
    }

    let lines: Vec<&str> = text.lines().collect();
    let mut drop = vec![false; lines.len()];
    let mut section = String::new();
    let mut last_seen: BTreeMap<(String, String), usize> = BTreeMap::new();

    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.starts_with('[') {
            section = t.to_string();
            continue;
        }
        if let Some(key) = key_of(line) {
            if let Some(prev) = last_seen.insert((section.clone(), key.to_string()), i) {
                drop[prev] = true;
                warnings.push(crate::strings::msg_toml_duplicate_key(label, key));
            }
        }
    }

    if drop.iter().any(|&d| d) {
        lines
            .iter()
            .enumerate()
            .filter(|(i, _)| !drop[*i])
            .map(|(_, l)| *l)
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        text.to_string()
    }
}

fn mix(a: &str, b: &str, t: f32) -> String {
    match (parse_hex(a), parse_hex(b)) {
        (Some((ar, ag, ab)), Some((br, bg, bb))) => {
            // The result is clamped to 0..=255 first, so the cast drops only the fraction.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let ch = |x: u8, y: u8| -> u8 {
                (f32::from(x) + (f32::from(y) - f32::from(x)) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            format!("#{:02x}{:02x}{:02x}", ch(ar, br), ch(ag, bg), ch(ab, bb))
        }
        _ => a.to_string(),
    }
}

fn relative_luminance(color: &str) -> Option<f64> {
    let (r, g, b) = parse_hex(color)?;
    let linear = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    Some(0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b))
}

fn chrome_line(border: &str, bg: &str, raised: &str, fg: &str) -> String {
    let contrast = |a: f64, b: f64| (a.max(b) + 0.05) / (a.min(b) + 0.05);
    let (Some(edge), Some(base), Some(panel)) = (
        relative_luminance(border),
        relative_luminance(bg),
        relative_luminance(raised),
    ) else {
        return border.to_string();
    };
    if contrast(edge, base).min(contrast(edge, panel)) < crate::tuning::theme::LINE_CONTRAST {
        // LINE_MIX is a 0..=1 blend factor; f32 holds it to well past one 8-bit channel step.
        #[allow(clippy::cast_possible_truncation)]
        let blend = crate::tuning::theme::LINE_MIX as f32;
        mix(raised, fg, blend)
    } else {
        border.to_string()
    }
}

fn contrast_fg(color: &str) -> String {
    match parse_hex(color) {
        Some((r, g, b)) => {
            let lum = (0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)) / 255.0;
            if lum > 0.55 {
                "#000000".into()
            } else {
                "#ffffff".into()
            }
        }
        None => "#ffffff".into(),
    }
}

fn rgba(color: &str, alpha: f32) -> String {
    match parse_hex(color) {
        Some((r, g, b)) => format!("rgba({r}, {g}, {b}, {alpha})"),
        None => color.to_string(),
    }
}

fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let s = s.strip_prefix('#')?;
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r, g, b))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The bookmarks file sits beside `drake.toml` in `$XDG_CONFIG_HOME/drake`,
    /// not in `$HOME/.config/drake`. The check runs in a child test process,
    /// so its environment stays out of the tests running in parallel here.
    #[test]
    fn bookmarks_live_in_the_configuration_folder() {
        const CHILD: &str = "DRAKE_TEST_BOOKMARKS_PATH_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(
                bookmarks_path(),
                Some(PathBuf::from("/xdg-config/drake/bookmarks"))
            );
            assert_eq!(
                config_path(),
                Some(PathBuf::from("/xdg-config/drake/drake.toml"))
            );
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            panic!("the test binary has a path");
        };
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "config::tests::bookmarks_live_in_the_configuration_folder",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env("XDG_CONFIG_HOME", "/xdg-config")
            .env("HOME", "/home/user")
            .output();
        let Ok(output) = output else {
            panic!("the child test ran");
        };
        assert!(
            output.status.success(),
            "child test failed:\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn parse_hex_refuses_non_hex_input_without_panicking() {
        assert_eq!(parse_hex("#1a2B3c"), Some((0x1a, 0x2b, 0x3c)));
        assert_eq!(
            parse_hex("#a\u{e9}bcd"),
            None,
            "six bytes, but not six hex digits"
        );
        assert_eq!(parse_hex("#+1+2+3"), None, "from_str_radix accepts a sign");
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(parse_hex("123456"), None);
    }

    #[test]
    fn chrome_line_nord_and_authored_borders() {
        let mut nord: BTreeMap<String, String> =
            toml::from_str(include_str!("../themes/nord.toml")).unwrap();
        derive_shades(&mut nord);
        let (r, g, b) = parse_hex(&nord["line"]).unwrap();
        for (actual, target) in [(r, 0x43u8), (g, 0x4c), (b, 0x5e)] {
            assert!(actual.abs_diff(target) <= 4);
        }
        for source in [
            include_str!("../themes/dark.toml"),
            include_str!("../themes/light.toml"),
        ] {
            let mut vars: BTreeMap<String, String> = toml::from_str(source).unwrap();
            let border = vars["border"].clone();
            derive_shades(&mut vars);
            assert_eq!(vars["line"], border);
        }
    }

    #[test]
    fn chrome_line_detects_collision_with_either_surface() {
        for (bg, raised) in [("#303030", "#808080"), ("#808080", "#303030")] {
            assert_ne!(chrome_line("#303030", bg, raised, "#ffffff"), "#303030");
        }
        assert_eq!(
            chrome_line("#808080", "#000000", "#101010", "#ffffff"),
            "#808080"
        );
        assert_eq!(
            chrome_line("currentColor", "#000000", "#101010", "#ffffff"),
            "currentColor"
        );
        assert_eq!(relative_luminance("#000000"), Some(0.0));
        assert_eq!(relative_luminance("#ffffff"), Some(1.0));
    }

    #[test]
    fn mix_endpoints_and_midpoint() {
        assert_eq!(mix("#000000", "#ffffff", 0.0), "#000000");
        assert_eq!(mix("#000000", "#ffffff", 1.0), "#ffffff");
        assert_eq!(mix("#000000", "#ffffff", 0.5), "#808080");
    }

    #[test]
    fn mix_unparseable_falls_back_to_first() {
        assert_eq!(mix("transparent", "#ffffff", 0.5), "transparent");
        assert_eq!(mix("#abc", "#ffffff", 0.5), "#abc");
    }

    #[test]
    fn fg_muted_reproduces_catppuccin_subtext0() {
        assert_eq!(mix("#cdd6f4", "#6c7086", 0.4), "#a6adc8");
    }

    fn parsed(text: &str) -> Config {
        parse(text, &mut Vec::new()).0
    }

    #[test]
    fn shelf_after_defaults_to_clear_and_specific_wins() {
        assert_eq!(parsed("").shelf.after_for(true), ShelfAfter::Clear);
        assert_eq!(
            parsed("[shelf]\nafter = \"keep\"\n").shelf.after_for(false),
            ShelfAfter::Keep
        );
        let shelf = parsed("[shelf]\nafter = \"keep\"\nafter_move = \"clear\"\n").shelf;
        assert_eq!(shelf.after_for(true), ShelfAfter::Clear);
        assert_eq!(shelf.after_for(false), ShelfAfter::Keep);
        assert_eq!(parsed("").shelf.undo_restore, ShelfUndo::Add);
        assert_eq!(
            parsed("[shelf]\nundo_restore = \"ask\"\n")
                .shelf
                .undo_restore,
            ShelfUndo::Ask
        );
    }

    #[test]
    fn a_broken_section_costs_only_itself() {
        let mut warnings = Vec::new();
        let (config, _) = parse(
            "[jobs_bar]\nhide = 5\n[view]\nfolders_first = false\n",
            &mut warnings,
        );
        assert!(
            config.jobs_bar.hide.is_empty(),
            "{:?}",
            config.jobs_bar.hide
        );
        assert!(!config.view.folders_first, "[view] still applied");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("jobs_bar"), "{warnings:?}");
    }

    #[test]
    fn numeric_settings_parse_and_out_of_range_values_are_clamped() {
        let mut warnings = Vec::new();
        let (config, _) = parse(
            "[timeouts]\nstat_ms = 9000\nprobe_ms = 5\n[typing]\ntype_ahead_ms = 1500\n\
             [thumbnails]\ncache_entries = 1\n",
            &mut warnings,
        );
        assert_eq!(
            config.timeouts.stat(),
            std::time::Duration::from_millis(9000)
        );
        assert_eq!(config.timeouts.probe_ms, 100, "below the floor → floor");
        assert_eq!(config.typing.type_ahead_ms, 1500);
        assert_eq!(
            config.typing.type_ahead_miss_ms, 300,
            "unset key keeps its default"
        );
        assert_eq!(config.thumbnails.cache_entries, 8);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("timeouts.probe_ms")));
    }

    #[test]
    fn shutdown_grace_defaults_to_30_s_takes_0_and_is_capped_at_an_hour() {
        let mut warnings = Vec::new();
        let (config, _) = parse("", &mut warnings);
        assert_eq!(
            config.jobs.shutdown_grace(),
            std::time::Duration::from_secs(30)
        );
        let (config, _) = parse("[jobs]\nshutdown_grace_secs = 0\n", &mut warnings);
        assert_eq!(
            config.jobs.shutdown_grace(),
            std::time::Duration::ZERO,
            "0 kills at once"
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let (config, _) = parse(
            "[jobs]\nshutdown_grace_secs = 9223372036854775807\n",
            &mut warnings,
        );
        assert_eq!(
            config.jobs.shutdown_grace_secs, 3600,
            "capped, so `Instant + grace` stays representable"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("jobs.shutdown_grace_secs")),
            "{warnings:?}"
        );
        warnings.clear();
        let (config, _) = parse("[jobs]\nshutdown_grace_secs = -1\n", &mut warnings);
        assert_eq!(
            config.jobs.shutdown_grace_secs, 30,
            "a negative value is rejected, the default applies"
        );
        assert!(!warnings.is_empty(), "the rejection is reported");
    }

    pub(crate) fn template_uncommented() -> String {
        let is_key_line = |rest: &str| {
            rest.split_once(" = ").is_some_and(|(key, _)| {
                let bare = |k: &str| {
                    !k.is_empty()
                        && k.chars().all(|c| {
                            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'
                        })
                };
                let quoted = |k: &str| {
                    k.len() > 2
                        && k.starts_with('"')
                        && k.ends_with('"')
                        && bare(&k[1..k.len() - 1].replace('.', "-"))
                };
                bare(key) || quoted(key)
            })
        };
        include_str!("../resources/drake.toml")
            .lines()
            .map(|line| match line.strip_prefix("# ") {
                Some(rest) if is_key_line(rest) => rest,
                _ => line,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn template_bindings_are_the_built_in_defaults() {
        use crate::core::binding::DRAKE;
        let mut warnings = Vec::new();
        let (config, _) = parse(&template_uncommented(), &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        let mut shared = config.bindings.clone();
        for mode in DRAKE.mode_ids() {
            let def = DRAKE.mode_def(mode);
            let built_in: toml::Table = def.defaults.parse().unwrap();
            let documented = match shared.remove(def.name) {
                Some(toml::Value::Table(t)) => t,
                _ => toml::Table::new(),
            };
            assert_eq!(documented, built_in, "template [bindings.{}]", def.name);
        }
        let defaults: toml::Table = DRAKE.defaults.parse().unwrap();
        assert_eq!(shared, defaults);
    }

    #[test]
    fn bindings_replace_keys() {
        let mut warnings = Vec::new();
        let (config, _) = parse(
            "[keys]\ncopy = 'F8'\n[bindings]\n\"view.mode\" = 'F9'\n",
            &mut warnings,
        );
        assert_eq!(warnings, [crate::strings::MSG_KEYS_REPLACED]);
        assert_eq!(config.bindings["view.mode"].as_str(), Some("F9"));
        let mut warnings = Vec::new();
        let (config, _) = parse("bindings = 'F9'\n", &mut warnings);
        assert!(config.bindings.is_empty());
        assert!(warnings[0].contains("[bindings]"), "{warnings:?}");
    }

    #[test]
    fn template_documents_the_defaults() {
        let mut warnings = Vec::new();
        let (config, _) = parse(&template_uncommented(), &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        let d = Config::default();
        let same = |a: &dyn std::fmt::Debug, b: &dyn std::fmt::Debug, what: &str| {
            assert_eq!(
                format!("{a:?}"),
                format!("{b:?}"),
                "template [{what}] differs from the default"
            );
        };
        same(&config.view, &d.view, "view");
        same(&config.preview, &d.preview, "preview");
        same(&config.typing, &d.typing, "typing");
        same(&config.status, &d.status, "status");
        same(&config.jobs_bar, &d.jobs_bar, "jobs_bar");
        same(&config.jobs, &d.jobs, "jobs");
        same(&config.timeouts, &d.timeouts, "timeouts");
        same(&config.flat, &d.flat, "flat");
        same(&config.thumbnails, &d.thumbnails, "thumbnails");
        same(&config.sidebar, &d.sidebar, "sidebar");
        same(&config.selection, &d.selection, "selection");
        same(&config.drake, &d.drake, "drake");
        same(&config.search, &d.search, "search");
        same(&config.recursive, &d.recursive, "recursive");
        same(&config.zoxide, &d.zoxide, "zoxide");
        same(&config.tabs, &d.tabs, "tabs");
        assert_eq!(config.shelf.after_for(true), d.shelf.after_for(true));
        assert_eq!(config.shelf.after_for(false), d.shelf.after_for(false));
        assert_eq!(config.shelf.undo_restore, d.shelf.undo_restore);
    }

    #[test]
    fn an_unknown_search_case_warns_and_falls_back() {
        let mut warnings = Vec::new();
        let (config, _) = parse("[search]\ncase = \"vim\"\n", &mut warnings);
        assert_eq!(config.search.case, "smart");
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("search.case") && w.contains("vim")),
            "{warnings:?}"
        );
        let mut warnings = Vec::new();
        let (config, _) = parse("[search]\ncase = \"sensitive\"\n", &mut warnings);
        assert_eq!(config.search.case, "sensitive");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn an_unknown_recursive_match_warns_and_falls_back() {
        let mut warnings = Vec::new();
        let (config, _) = parse(
            "[recursive]\nmatch = \"regex\"\nmax_entries = 5\n",
            &mut warnings,
        );
        assert_eq!(config.recursive.match_mode, "mixed");
        assert_eq!(config.recursive.max_entries, 100, "clamped");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("recursive.match") && w.contains("regex")),
            "{warnings:?}"
        );
        let mut warnings = Vec::new();
        let (config, _) = parse("[recursive]\nmatch = \"substring\"\n", &mut warnings);
        assert_eq!(config.recursive.match_mode, "substring");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn absent_file_is_all_defaults_without_warnings() {
        let mut warnings = Vec::new();
        let (config, _) = parse("", &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(config.view.folders_first);
        assert!(config.columns.order.is_none());
        assert!(!config.preview.line_numbers);
        assert_eq!(config.git.symbols, GitSymbolsSection::default());
    }

    #[test]
    fn duplicate_key_later_value_wins() {
        let mut warnings = Vec::new();
        let text = "[theme]\npreset = \"dark\"\naccent = \"#111111\"\naccent = \"#222222\"\n";
        let deduped = dedupe_toml_keys(text, "test", &mut warnings);
        let parsed: BTreeMap<String, toml::Value> =
            toml::from_str(&deduped).expect("deduped text must parse");
        let theme = parsed["theme"].as_table().unwrap();
        assert_eq!(theme["accent"].as_str(), Some("#222222"));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("duplicate key 'accent'"));
    }

    #[test]
    fn duplicate_in_different_sections_is_no_duplicate() {
        let mut warnings = Vec::new();
        let text = "[a]\nx = 1\n[b]\nx = 2\n";
        let deduped = dedupe_toml_keys(text, "test", &mut warnings);
        assert_eq!(deduped, text);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn clean_text_passes_through_unchanged() {
        let mut warnings = Vec::new();
        let text = "# comment\n[theme]\npreset = \"nord\"\n";
        assert_eq!(dedupe_toml_keys(text, "test", &mut warnings), text);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn all_settings_survive_a_dup_keyed_config() {
        let text = "\
[columns]
order = [\"name\"]
order = [\"name\", \"size\"]
[view]
folders_first = true
folders_first = false
[jobs_bar]
hide = [\"listing\"]
hide = [\"details\"]
[preview]
line_numbers = false
line_numbers = true
[git.symbols]
staged = \"S\"
staged = \"+\"
";
        let mut warnings = Vec::new();
        let (config, _) = parse(text, &mut warnings);
        assert_eq!(warnings.len(), 5, "one dup per section: {warnings:?}");
        assert_eq!(config.columns.order.unwrap(), vec!["name", "size"]);
        assert!(!config.view.folders_first);
        assert_eq!(config.jobs_bar.hide, vec!["details"]);
        assert!(config.preview.line_numbers);
        assert_eq!(config.git.symbols.staged.as_deref(), Some("+"));
    }

    #[test]
    fn all_shipped_themes_parse_and_are_complete() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes");
        let mut count = 0;
        for entry in std::fs::read_dir(&dir).expect("themes/ dir must exist") {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            count += 1;
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&path).unwrap();
            let map: BTreeMap<String, toml::Value> =
                toml::from_str(&text).unwrap_or_else(|e| panic!("theme {name}: {e}"));
            for role in THEME_VARS {
                let v = map
                    .get(role)
                    .unwrap_or_else(|| panic!("theme {name}: missing '{role}'"));
                let s = v
                    .as_str()
                    .unwrap_or_else(|| panic!("theme {name}: '{role}' not a string"));
                assert!(
                    parse_hex(s).is_some(),
                    "theme {name}: '{role}' = '{s}' is not #rrggbb"
                );
            }
            for key in map.keys() {
                assert!(
                    THEME_VARS.contains(&key.as_str()),
                    "theme {name}: unknown key '{key}'"
                );
            }
        }
        assert!(count >= 2, "expected several shipped themes, found {count}");
    }

    #[test]
    fn a_theme_value_that_could_end_its_css_declaration_is_ignored() {
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "accent".to_string(),
            toml::Value::String("red;} * {color:red".into()),
        );
        overrides.insert("fg".to_string(), toml::Value::String("rgb(1, 2, 3)".into()));
        let section = ThemeSection {
            preset: None,
            overrides,
        };
        let mut warnings = Vec::new();
        let theme = resolve_theme(&section, &mut warnings);
        let accent = theme.vars.get("accent").cloned().unwrap_or_default();
        assert!(!accent.contains(';'), "injected value kept: {accent}");
        assert_eq!(
            theme.vars.get("fg").map(String::as_str),
            Some("rgb(1, 2, 3)")
        );
        assert!(
            warnings.iter().any(|w| w.contains("accent")),
            "no warning names the value: {warnings:?}"
        );
    }

    #[test]
    fn a_preset_name_never_leaves_the_themes_folder() {
        let dir = crate::scratch::Scratch::new("drake-theme-preset");
        std::fs::write(dir.join("outside.toml"), "accent = \"#123456\"\n").expect("theme");
        let preset = dir.join("outside").to_string_lossy().into_owned();
        let section = ThemeSection {
            preset: Some(preset),
            overrides: BTreeMap::new(),
        };
        let theme = resolve_theme(&section, &mut Vec::new());
        assert_ne!(
            theme.vars.get("accent").map(String::as_str),
            Some("#123456"),
            "a preset outside the themes folder was loaded"
        );
    }

    #[test]
    fn default_theme_resolves_every_role() {
        let theme = resolve_theme(&ThemeSection::default(), &mut Vec::new());
        for role in THEME_VARS {
            assert!(theme.vars.contains_key(role), "missing role {role}");
        }
        assert!(theme.vars.contains_key("fg-muted"));
    }
}

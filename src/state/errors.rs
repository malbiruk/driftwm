//! On-screen compositor error bar state. Errors are keyed by source so each
//! source contributes at most one message; the bar shows the union and clears
//! per-source as each problem is resolved (config reload, background reload).

use super::DriftWm;

/// Collapse config warnings into one line for the error bar (the bar has room
/// for one; the full list stays in the log): first message, plus `(+N more)`.
pub fn summarize_config_errors(warnings: &[String]) -> Option<String> {
    let first = warnings.first()?;
    Some(match warnings.len() {
        1 => first.clone(),
        n => format!("{first} (+{} more)", n - 1),
    })
}

/// The error bar's line when xkb rejects the layout the system gave and
/// `in_use` is loaded instead. Start-up and reload both take it from here, so
/// a reload that meets the same rejected layout says what start-up said.
pub fn system_layout_error(in_use: &str) -> String {
    format!(
        "keyboard: the system's keyboard layout is not valid, using {in_use}; \
         [input.keyboard] layout in the config replaces it"
    )
}

/// The error bar's line when the system's layouts have nothing to switch them
/// and `[keybindings]` names the chord a tap would take. No value from the
/// system goes into it.
pub const UNSWITCHED_LAYOUTS_ERROR: &str = "keyboard: the system's layouts have no key to switch them; bind switch-layout in [keybindings] or set layout in [input.keyboard]";

/// Source of a compositor-generated error shown in the on-screen error bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ErrorSource {
    /// Config file read/parse failure (the old config stays active).
    Config,
    /// Background image load/upload failure (falls back to the default shader).
    Background,
    /// Invalid keyboard layout/variant/options/model (falls back to the default
    /// layout at startup, or keeps the previous layout on reload).
    Keyboard,
    /// An automatic output scale cut two outputs apart (the layout stays as is).
    Outputs,
    /// A window rule written for a panel, where only layer rules count.
    PanelRules,
}

/// Some programs give every layer surface a new name.
const MAX_SEEN_NAMESPACES: usize = 256;

impl DriftWm {
    /// Show `message` for `source` in the error bar. No-op (and no redraw) when
    /// that source's message is unchanged.
    pub fn set_error(&mut self, source: ErrorSource, message: impl Into<String>) {
        let message = message.into();
        if self.errors.get(&source) != Some(&message) {
            self.errors.insert(source, message);
            self.mark_all_dirty();
        }
    }

    /// Clear `source`'s error once the problem is resolved. No-op if not set.
    pub fn clear_error(&mut self, source: ErrorSource) {
        if self.errors.remove(&source).is_some() {
            self.mark_all_dirty();
        }
    }

    /// Remember that a layer surface called `namespace` opened, and say so if a
    /// window rule is written for it.
    pub fn note_layer_namespace(&mut self, namespace: &str) {
        if self.seen_layer_namespaces.contains(namespace)
            || self.seen_layer_namespaces.len() == MAX_SEEN_NAMESPACES
        {
            return;
        }
        self.seen_layer_namespaces.insert(namespace.to_string());
        if let Some(message) = self.config.misplaced_panel_rule(namespace) {
            tracing::warn!("{message}");
            self.show_misplaced_panel_rules(&self.misplaced_panel_rules());
        }
    }

    /// Say again, for a new config, which window rules are written for a layer
    /// surface seen so far.
    pub(super) fn recheck_panel_rules(&mut self) {
        let messages = self.misplaced_panel_rules();
        for message in &messages {
            tracing::warn!("{message}");
        }
        self.show_misplaced_panel_rules(&messages);
    }

    fn misplaced_panel_rules(&self) -> Vec<String> {
        self.seen_layer_namespaces
            .iter()
            .filter_map(|namespace| self.config.misplaced_panel_rule(namespace))
            .collect()
    }

    fn show_misplaced_panel_rules(&mut self, messages: &[String]) {
        match summarize_config_errors(messages) {
            Some(message) => self.set_error(ErrorSource::PanelRules, message),
            None => self.clear_error(ErrorSource::PanelRules),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::summarize_config_errors;

    #[test]
    fn summarize_empty_is_none() {
        assert_eq!(summarize_config_errors(&[]), None);
    }

    #[test]
    fn summarize_single_is_verbatim() {
        let w = vec!["bad thing".to_string()];
        assert_eq!(summarize_config_errors(&w), Some("bad thing".to_string()));
    }

    #[test]
    fn summarize_multiple_appends_count() {
        let w = ["a", "b", "c"].map(String::from).to_vec();
        assert_eq!(summarize_config_errors(&w), Some("a (+2 more)".to_string()));
    }
}

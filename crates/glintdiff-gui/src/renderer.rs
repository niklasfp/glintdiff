//! How the window draws: the `[ui] renderer` setting, the `--renderer` switch and Rune's
//! `RUNE_CPU_FIRST` variable, which `main.rs` turns into the `CpuFirst` the window opens with.
//!
//! The order is `RUNE_CPU_FIRST`, then `--renderer`, then the setting. Rune reads the variable
//! itself and lets it win over what the app hands it; [`RendererChoice::resolve`] works the same
//! order out here so that Settings can say what overrides the setting. Which values of the
//! variable Rune takes is mirrored by [`environment_choice`]: one it ignores is no override.
//!
//! The choice is made when the window opens, so a change of the setting takes effect at the
//! next start. A headless render draws as it always has: Rune ignores the choice there, and
//! `main.rs` does not make one.

use glintdiff_core::config::Renderer;
use rune::CpuFirst;

/// Rune's variable that overrides what the app chooses.
pub const ENVIRONMENT_VARIABLE: &str = "RUNE_CPU_FIRST";

/// What `CpuFirst` each choice of the setting and the switch is.
///
/// `Auto` is what the app has always opened with. `Gpu` opens at once and hands over to the GPU
/// as soon as there is one, a software one included, and stays on the CPU where there is none.
/// `Only` stays on the CPU.
pub fn cpu_first(renderer: Renderer) -> CpuFirst {
    match renderer {
        Renderer::Auto => CpuFirst::Auto,
        Renderer::Gpu => CpuFirst::Gpu,
        Renderer::Cpu => CpuFirst::Only,
    }
}

/// What Rune makes of a value of `RUNE_CPU_FIRST`, and `None` for a value it ignores: an
/// empty or unknown one leaves the app's choice in effect.
pub fn environment_choice(value: &str) -> Option<CpuFirst> {
    let value = value.trim();
    let is = |word: &str| value.eq_ignore_ascii_case(word);
    if value == "0" || is("off") {
        Some(CpuFirst::Off)
    } else if is("only") {
        Some(CpuFirst::Only)
    } else if is("auto") {
        Some(CpuFirst::Auto)
    } else if is("gpu") || is("prefer-gpu") {
        Some(CpuFirst::Gpu)
    } else {
        None
    }
}

/// Where the choice the window opens with comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RendererSource {
    /// `[ui] renderer`, or its default.
    Setting,
    /// `--renderer` on the command line.
    Switch(Renderer),
    /// `RUNE_CPU_FIRST`, as it is set.
    Environment(String),
}

/// How this run's window draws, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RendererChoice {
    /// What the window is opened with.
    pub cpu_first: CpuFirst,
    pub source: RendererSource,
}

impl RendererChoice {
    /// The choice for `RUNE_CPU_FIRST` as set (`environment`), `--renderer` (`switch`) and the
    /// setting, in that order.
    pub fn resolve(environment: Option<&str>, switch: Option<Renderer>, setting: Renderer) -> Self {
        if let Some(value) = environment
            && let Some(cpu_first) = environment_choice(value)
        {
            return Self {
                cpu_first,
                source: RendererSource::Environment(value.trim().to_string()),
            };
        }
        match switch {
            Some(renderer) => Self {
                cpu_first: cpu_first(renderer),
                source: RendererSource::Switch(renderer),
            },
            None => Self {
                cpu_first: cpu_first(setting),
                source: RendererSource::Setting,
            },
        }
    }

    /// The choice for this process: its `RUNE_CPU_FIRST`, `switch` and `setting`.
    pub fn for_process(switch: Option<Renderer>, setting: Renderer) -> Self {
        let environment = std::env::var(ENVIRONMENT_VARIABLE).ok();
        Self::resolve(environment.as_deref(), switch, setting)
    }

    /// What Settings says when the setting is not what this run draws with, and `None` when it
    /// is.
    pub fn override_note(&self) -> Option<String> {
        match &self.source {
            RendererSource::Setting => None,
            RendererSource::Switch(renderer) => Some(format!(
                "This run was started with --renderer {}, which comes before this setting.",
                renderer.key()
            )),
            RendererSource::Environment(value) => Some(format!(
                "{ENVIRONMENT_VARIABLE}={value} is set, which comes before this setting."
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_choice_opens_the_window_with_its_cpu_first() {
        assert_eq!(cpu_first(Renderer::Auto), CpuFirst::Auto);
        assert_eq!(cpu_first(Renderer::Gpu), CpuFirst::Gpu);
        assert_eq!(cpu_first(Renderer::Cpu), CpuFirst::Only);
        // With nothing chosen the window opens as it always has.
        assert_eq!(cpu_first(Renderer::default()), CpuFirst::default());
    }

    #[test]
    fn the_environment_comes_before_the_switch_which_comes_before_the_setting() {
        let setting_only = RendererChoice::resolve(None, None, Renderer::Cpu);
        assert_eq!(setting_only.cpu_first, CpuFirst::Only);
        assert_eq!(setting_only.source, RendererSource::Setting);
        assert_eq!(setting_only.override_note(), None);

        let switch = RendererChoice::resolve(None, Some(Renderer::Gpu), Renderer::Cpu);
        assert_eq!(switch.cpu_first, CpuFirst::Gpu);
        assert_eq!(switch.source, RendererSource::Switch(Renderer::Gpu));
        assert!(
            switch
                .override_note()
                .is_some_and(|note| note.contains("--renderer gpu"))
        );

        let environment =
            RendererChoice::resolve(Some(" only "), Some(Renderer::Gpu), Renderer::Auto);
        assert_eq!(environment.cpu_first, CpuFirst::Only);
        assert_eq!(
            environment.source,
            RendererSource::Environment("only".to_string())
        );
        assert!(
            environment
                .override_note()
                .is_some_and(|note| note.contains("RUNE_CPU_FIRST=only"))
        );
    }

    #[test]
    fn a_value_rune_ignores_is_no_override() {
        for ignored in ["", "  ", "cpu", "yes", "1"] {
            assert_eq!(environment_choice(ignored), None, "{ignored:?}");
            let choice = RendererChoice::resolve(Some(ignored), None, Renderer::Gpu);
            assert_eq!(choice.cpu_first, CpuFirst::Gpu, "{ignored:?}");
            assert_eq!(choice.source, RendererSource::Setting, "{ignored:?}");
        }
    }

    #[test]
    fn every_value_rune_takes_is_read_as_rune_reads_it() {
        for (value, expected) in [
            ("0", CpuFirst::Off),
            ("off", CpuFirst::Off),
            ("OFF", CpuFirst::Off),
            ("only", CpuFirst::Only),
            ("auto", CpuFirst::Auto),
            ("gpu", CpuFirst::Gpu),
            ("prefer-gpu", CpuFirst::Gpu),
        ] {
            assert_eq!(environment_choice(value), Some(expected), "{value:?}");
        }
    }
}

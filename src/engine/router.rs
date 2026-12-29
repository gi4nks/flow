use std::sync::Arc;

use crate::config::{effective_max_turns_for_profile, ResolvedConfig};
use crate::error::FlowError;
use crate::runners::cli::GenericCliAdapter;
use crate::runners::native::NativeOpenAiRunner;
use crate::runners::pidev::PiDevAdapter;
use crate::runners::{PhaseKind, PhaseRunner};

pub struct PhaseRouter {
    plan: Arc<dyn PhaseRunner>,
    step: Arc<dyn PhaseRunner>,
    triage: Arc<dyn PhaseRunner>,
    handoff: Arc<dyn PhaseRunner>,
    complete: Arc<dyn PhaseRunner>,
}

impl PhaseRouter {
    pub fn from_config(cfg: &ResolvedConfig) -> Result<Self, FlowError> {
        if let Some(wf) = &cfg.active_workflow {
            let get_prof = |name: &str| {
                cfg.global.profiles.get(name).ok_or_else(|| {
                    FlowError::Config(format!("unknown profile '{name}' referenced by workflow"))
                })
            };
            let p_plan = get_prof(&wf.plan)?;
            let p_step = get_prof(&wf.step)?;
            let p_triage = get_prof(&wf.triage)?;
            let p_handoff = get_prof(&wf.handoff)?;
            let p_complete = get_prof(&wf.complete)?;
            return Ok(Self {
                plan: resolve_runner_with_model(
                    p_plan.runner_spec(),
                    p_plan.model.as_deref(),
                    p_plan.allow_skip_permissions,
                    cfg,
                )?,
                step: resolve_runner_with_options(
                    p_step.runner_spec(),
                    p_step.model.as_deref(),
                    p_step.allow_skip_permissions,
                    Some(p_step),
                    cfg,
                )?,
                triage: resolve_runner_with_model(
                    p_triage.runner_spec(),
                    p_triage.model.as_deref(),
                    p_triage.allow_skip_permissions,
                    cfg,
                )?,
                handoff: resolve_runner_with_model(
                    p_handoff.runner_spec(),
                    p_handoff.model.as_deref(),
                    p_handoff.allow_skip_permissions,
                    cfg,
                )?,
                complete: resolve_runner_with_model(
                    p_complete.runner_spec(),
                    p_complete.model.as_deref(),
                    p_complete.allow_skip_permissions,
                    cfg,
                )?,
            });
        }

        let p = &cfg.active_profile;
        Ok(Self {
            plan: resolve_runner(p.runner_spec(), p.allow_skip_permissions, cfg)?,
            step: resolve_runner_with_options(
                p.runner_spec(),
                p.model.as_deref(),
                p.allow_skip_permissions,
                Some(p),
                cfg,
            )?,
            triage: resolve_runner(p.runner_spec(), p.allow_skip_permissions, cfg)?,
            handoff: resolve_runner(p.runner_spec(), p.allow_skip_permissions, cfg)?,
            complete: resolve_runner(p.runner_spec(), p.allow_skip_permissions, cfg)?,
        })
    }

    pub fn single(runner: Arc<dyn PhaseRunner>) -> Self {
        Self {
            plan: runner.clone(),
            step: runner.clone(),
            triage: runner.clone(),
            handoff: runner.clone(),
            complete: runner,
        }
    }

    pub fn for_phase(&self, phase: PhaseKind) -> &dyn PhaseRunner {
        match phase {
            PhaseKind::Plan => self.plan.as_ref(),
            PhaseKind::Step => self.step.as_ref(),
            PhaseKind::Triage => self.triage.as_ref(),
            PhaseKind::Handoff => self.handoff.as_ref(),
            PhaseKind::Complete => self.complete.as_ref(),
        }
    }
}

pub fn resolve_runner(
    spec: &str,
    allow_skip_permissions: bool,
    cfg: &ResolvedConfig,
) -> Result<Arc<dyn PhaseRunner>, FlowError> {
    resolve_runner_with_model(
        spec,
        cfg.active_profile.model.as_deref(),
        allow_skip_permissions,
        cfg,
    )
}

pub fn resolve_runner_with_model(
    spec: &str,
    default_model: Option<&str>,
    allow_skip_permissions: bool,
    cfg: &ResolvedConfig,
) -> Result<Arc<dyn PhaseRunner>, FlowError> {
    resolve_runner_with_options(spec, default_model, allow_skip_permissions, None, cfg)
}

fn resolve_runner_with_options(
    spec: &str,
    default_model: Option<&str>,
    allow_skip_permissions: bool,
    step_profile: Option<&crate::config::ProfileConfig>,
    cfg: &ResolvedConfig,
) -> Result<Arc<dyn PhaseRunner>, FlowError> {
    let (base_spec, inline_model) = match spec.split_once('@') {
        Some((r, m)) if !m.trim().is_empty() => (r, Some(m.trim().to_string())),
        _ => (spec, None),
    };
    let model = inline_model.or_else(|| default_model.map(str::to_string));

    match base_spec {
        "pi-dev" => return Ok(Arc::new(PiDevAdapter::default().with_model(model))),
        "agy" => {
            return Ok(Arc::new(
                GenericCliAdapter::agy()
                    .with_model(model)
                    .with_allow_skip_permissions(allow_skip_permissions),
            ))
        }
        "opencode" => return Ok(Arc::new(GenericCliAdapter::opencode().with_model(model))),
        "codex" => return Ok(Arc::new(GenericCliAdapter::codex().with_model(model))),
        "lens" => return Ok(Arc::new(GenericCliAdapter::lens())),
        _ => {}
    }
    if let Some(prov_name) = spec.strip_prefix("native:") {
        let provider = cfg
            .global
            .providers
            .get(prov_name)
            .cloned()
            .ok_or_else(|| {
                FlowError::Config(format!(
                    "unknown provider '{prov_name}' in runner spec '{spec}'"
                ))
            })?;
        let max_turns =
            effective_max_turns_for_profile(Some(&cfg.active_profile_name), &cfg.project);
        let warm_session = step_profile
            .map(|p| {
                let effective_window = p
                    .context_window
                    .or_else(|| (provider.context_window > 0).then_some(provider.context_window));
                let cache_prompt = provider.cache_prompt.unwrap_or(false);
                p.step_session.resolve_warm(effective_window, cache_prompt)
            })
            .unwrap_or(false);
        return Ok(Arc::new(
            NativeOpenAiRunner::new(spec, provider)
                .with_max_turns(Some(max_turns))
                .with_pre_exec(cfg.global.hooks.pre_exec.clone())
                .with_warm_session(warm_session),
        ));
    }
    Err(FlowError::Config(format!(
        "unsupported runner spec: '{spec}'"
    )))
}

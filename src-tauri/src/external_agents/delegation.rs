use super::types::RuntimeAgentDef;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Authority {
    Workspace,
    WorkspaceAutomatic,
    Prompted,
    Unrestricted,
    Native,
}

impl Authority {
    pub(crate) fn builtin(approval_policy: &str) -> Self {
        if approval_policy.trim() == "auto" {
            Self::Unrestricted
        } else {
            Self::Prompted
        }
    }

    pub(crate) fn permits(self, target: Self) -> bool {
        use Authority::*;
        match self {
            Unrestricted => true,
            Workspace => target == Workspace,
            WorkspaceAutomatic => matches!(target, Workspace | WorkspaceAutomatic),
            Prompted => target == Prompted,
            Native => false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DelegationPolicy {
    default: Authority,
    selected: &'static [(&'static str, Authority)],
    target_mode: Option<&'static str>,
}

use Authority::{Native, Prompted, Unrestricted, Workspace, WorkspaceAutomatic};

// Native configuration can change authority outside Kivio. Only an unrestricted parent or
// a child-specific user grant can adopt it across providers.
pub(crate) const NATIVE: DelegationPolicy = DelegationPolicy {
    default: Native,
    selected: &[],
    target_mode: None,
};

pub(crate) const OPENCODE: DelegationPolicy = DelegationPolicy {
    default: Unrestricted,
    selected: &[("full", Unrestricted), ("build", Native)],
    target_mode: Some("build"),
};

pub(crate) const CODEX: DelegationPolicy = DelegationPolicy {
    default: Unrestricted,
    selected: &[
        ("workspace-write", Workspace),
        ("danger-full-access", Unrestricted),
    ],
    target_mode: Some("workspace-write"),
};

pub(crate) const DSH: DelegationPolicy = DelegationPolicy {
    // DSH's workspace-write preset governs SDK tools, not an OS sandbox.
    default: Unrestricted,
    selected: &[
        ("workspace-write", Native),
        ("danger-full-access", Unrestricted),
    ],
    target_mode: Some("workspace-write"),
};

pub(crate) const ANTIGRAVITY: DelegationPolicy = DelegationPolicy {
    default: Unrestricted,
    selected: &[
        ("sandbox", Workspace),
        ("accept-edits", Prompted),
        ("always-proceed", Unrestricted),
    ],
    target_mode: Some("sandbox"),
};

pub(crate) const GROK: DelegationPolicy = DelegationPolicy {
    default: Unrestricted,
    selected: &[
        ("strict", WorkspaceAutomatic),
        ("ask", Prompted),
        ("full", Unrestricted),
    ],
    target_mode: Some("ask"),
};

pub(crate) const CLAUDE: DelegationPolicy = DelegationPolicy {
    default: Unrestricted,
    selected: &[
        ("default", Prompted),
        ("acceptEdits", Prompted),
        ("auto", Prompted),
        ("bypassPermissions", Unrestricted),
    ],
    target_mode: Some("default"),
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct DelegatedAgent<'a> {
    pub(crate) def: &'static RuntimeAgentDef,
    pub(crate) sandbox: Option<&'a str>,
    pub(crate) inherit: bool,
    pub(crate) requires_confirmation: bool,
}

impl<'a> DelegatedAgent<'a> {
    pub(crate) fn with_registered_sandbox(self, sandbox: Option<&'a str>) -> Self {
        if !self.inherit && sandbox == self.def.delegation.target_mode {
            return Self { sandbox, ..self };
        }
        self
    }
}

impl DelegationPolicy {
    pub(crate) fn is_unrestricted(&self, mode: Option<&str>) -> bool {
        self.authority(mode) == Unrestricted
    }

    pub(crate) fn authority(&self, mode: Option<&str>) -> Authority {
        match mode.map(str::trim) {
            None | Some("") => self.default,
            Some(mode) => self
                .selected
                .iter()
                .find(|(name, _)| *name == mode)
                .map(|(_, authority)| *authority)
                .unwrap_or(Native),
        }
    }
}

impl RuntimeAgentDef {
    pub(crate) fn delegate_from(
        authority: Authority,
        target: &'static Self,
    ) -> DelegatedAgent<'static> {
        let target_policy = target.delegation;
        let target_sandbox = if authority == Unrestricted {
            target_policy
                .selected
                .iter()
                .find(|(_, authority)| *authority == Unrestricted)
                .map(|(mode, _)| *mode)
                .or(target_policy.target_mode)
        } else {
            target_policy.target_mode
        };
        DelegatedAgent {
            def: target,
            sandbox: target_sandbox,
            inherit: false,
            requires_confirmation: !authority.permits(target_policy.authority(target_sandbox)),
        }
    }

    pub(crate) fn delegate_to<'a>(
        &self,
        sandbox: Option<&'a str>,
        target: &'static Self,
    ) -> DelegatedAgent<'a> {
        if self.id == target.id {
            return DelegatedAgent {
                def: target,
                sandbox,
                inherit: true,
                requires_confirmation: false,
            };
        }
        Self::delegate_from(self.delegation.authority(sandbox), target)
    }

    #[cfg(test)]
    pub(crate) fn permits_target(&self, sandbox: Option<&str>, target: DelegatedAgent<'_>) -> bool {
        self.delegation
            .authority(sandbox)
            .permits(target.def.delegation.authority(target.sandbox))
    }
}

#[cfg(test)]
mod tests {
    use super::super::registry::get_agent_def;

    #[test]
    fn delegation_uses_full_access_by_default_and_honors_explicit_limits() {
        let codex = get_agent_def("codex").unwrap();
        let antigravity = get_agent_def("antigravity").unwrap();
        let grok = get_agent_def("grok").unwrap();
        let full = codex.delegate_to(None, antigravity);
        assert_eq!(full.sandbox, Some("always-proceed"));
        assert!(!full.requires_confirmation);

        let workspace = codex.delegate_to(Some("workspace-write"), antigravity);
        assert_eq!(workspace.sandbox, Some("sandbox"));
        assert!(!workspace.requires_confirmation);
        assert!(!codex.permits_target(Some("workspace-write"), full));

        let prompted = grok.delegate_to(Some("ask"), codex);
        assert_eq!(prompted.sandbox, Some("workspace-write"));
        assert!(prompted.requires_confirmation);
    }
}

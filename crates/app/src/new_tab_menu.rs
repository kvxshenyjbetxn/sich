use sich_proto::AgentKind;

use crate::handoff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NewTabChoice {
    Shell,
    Agent(AgentKind),
}

pub(crate) fn new_tab_choices() -> &'static [NewTabChoice] {
    use NewTabChoice::*;
    &[
        Shell,
        Agent(AgentKind::Claude),
        Agent(AgentKind::Codex),
        Agent(AgentKind::Omp),
    ]
}

impl NewTabChoice {
    pub(crate) fn command(self) -> Option<&'static str> {
        match self {
            Self::Shell => None,
            Self::Agent(kind) => handoff::launch_command(kind),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use NewTabChoice::*;

    #[test]
    fn shell_then_supported_agents_in_menu_order() {
        assert_eq!(
            new_tab_choices(),
            &[Shell, Agent(AgentKind::Claude), Agent(AgentKind::Codex), Agent(AgentKind::Omp)]
        );
    }

    #[test]
    fn only_agent_items_type_a_command() {
        assert_eq!(Shell.command(), None);
        for &choice in new_tab_choices() {
            if let Agent(kind) = choice {
                assert!(choice.command().is_some());
                assert_eq!(choice.command(), handoff::launch_command(kind));
            }
        }
        assert_eq!(Agent(AgentKind::Other).command(), None);
    }
}

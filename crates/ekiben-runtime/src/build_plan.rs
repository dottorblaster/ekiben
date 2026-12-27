#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BuildPlan {
    pub system_setup: Option<String>,
    pub harness_install: Option<String>,
}

impl BuildPlan {
    pub fn is_empty(&self) -> bool {
        self.system_setup.is_none() && self.harness_install.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_plan_is_empty() {
        assert_eq!(BuildPlan::default(), BuildPlan::default());
        assert!(BuildPlan::default().is_empty());
    }

    #[test]
    fn detects_non_empty_plans() {
        let system_only = BuildPlan {
            system_setup: Some("setup".into()),
            harness_install: None,
        };
        assert!(!system_only.is_empty());

        let harness_only = BuildPlan {
            system_setup: None,
            harness_install: Some("install".into()),
        };
        assert!(!harness_only.is_empty());

        let combined = BuildPlan {
            system_setup: Some("setup".into()),
            harness_install: Some("install".into()),
        };
        assert!(!combined.is_empty());
    }
}

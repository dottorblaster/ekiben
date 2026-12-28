use crate::harness::HarnessFile;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BuildPlan {
    pub system_setup: Option<String>,
    pub harness_files: Vec<HarnessFile>,
    pub harness_install: Option<String>,
}

impl BuildPlan {
    pub fn is_empty(&self) -> bool {
        self.system_setup.is_none()
            && self.harness_files.is_empty()
            && self.harness_install.is_none()
    }

    pub(crate) fn requires_guest_network(&self) -> bool {
        self.system_setup.is_some() || self.harness_install.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_plan_is_empty() {
        assert_eq!(BuildPlan::default(), BuildPlan::default());
        assert!(BuildPlan::default().is_empty());
        assert!(!BuildPlan::default().requires_guest_network());
    }

    #[test]
    fn detects_non_empty_plans() {
        let system_only = BuildPlan {
            system_setup: Some("setup".into()),
            ..BuildPlan::default()
        };
        assert!(!system_only.is_empty());
        assert!(system_only.requires_guest_network());

        let files_only = BuildPlan {
            harness_files: vec![HarnessFile {
                source: "/tmp/harness".into(),
                target: "/opt/harness".into(),
            }],
            ..BuildPlan::default()
        };
        assert!(!files_only.is_empty());
        assert!(!files_only.requires_guest_network());

        let harness_only = BuildPlan {
            harness_install: Some("install".into()),
            ..BuildPlan::default()
        };
        assert!(!harness_only.is_empty());
        assert!(harness_only.requires_guest_network());

        let combined = BuildPlan {
            system_setup: Some("setup".into()),
            harness_files: vec![HarnessFile {
                source: "/tmp/harness".into(),
                target: "/opt/harness".into(),
            }],
            harness_install: Some("install".into()),
        };
        assert!(!combined.is_empty());
        assert!(combined.requires_guest_network());
    }
}

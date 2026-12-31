//! Deterministic failures are confined to tests and to one synthetic owner.
//! No process-wide knob, ambient filesystem check or drive-filling test.
#[derive(Clone, Debug, Default)]
pub(crate) struct Fault {
    #[cfg(test)]
    target: std::sync::Arc<std::sync::Mutex<Option<&'static str>>>,
    #[cfg(test)]
    held: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl Fault {
    #[cfg(test)]
    pub(crate) fn once(&self, stage: &'static str) {
        *super::lock(&self.target) = Some(stage);
    }

    #[cfg(test)]
    pub(crate) fn hold(&self, stages: &[&'static str]) {
        *super::lock(&self.held) = stages.to_vec();
    }

    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            clippy::unnecessary_wraps,
            reason = "production builds inline the successful branch of this test seam"
        )
    )]
    #[inline]
    pub(crate) fn check(&self, stage: &'static str) -> std::io::Result<()> {
        #[cfg(not(test))]
        let _ = stage;
        #[cfg(test)]
        {
            if super::lock(&self.held).contains(&stage) {
                return Err(std::io::Error::from_raw_os_error(112));
            }
            let mut target = super::lock(&self.target);
            if *target == Some(stage) {
                *target = None;
                return Err(std::io::Error::from_raw_os_error(112));
            }
        }
        Ok(())
    }
}

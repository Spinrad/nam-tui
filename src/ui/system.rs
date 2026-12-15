//! Where the System page gets its report: the real collector, or a fixed one
//! in tests.

use crate::system::SystemReport;
use crate::ui::{pages, App};

impl App {
    pub(super) fn real_system_report(&self) -> SystemReport {
        pages::system::collect(
            &self.engine,
            self.audio_device(),
            self.rt_priority,
            self.config.no_rt,
        )
    }

    #[cfg(test)]
    pub(super) fn next_system_report(&mut self) -> SystemReport {
        if let Some(collector) = self.system_collector.as_mut() {
            collector()
        } else {
            self.real_system_report()
        }
    }

    #[cfg(not(test))]
    pub(super) fn next_system_report(&mut self) -> SystemReport {
        self.real_system_report()
    }

    pub(super) fn collect_system(&mut self) {
        let previous =
            pages::system::selected_id(self.system_report.as_ref(), self.selected_system);
        let report = self.next_system_report();
        self.selected_system = previous
            .and_then(|id| pages::system::find_check(&report, id))
            .unwrap_or(0);
        self.system_report = Some(report);
    }

    #[cfg(test)]
    pub(super) fn set_system_collector(
        &mut self,
        collector: impl FnMut() -> SystemReport + 'static,
    ) {
        self.system_collector = Some(Box::new(collector));
    }
}

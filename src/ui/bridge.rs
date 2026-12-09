use std::sync::{Arc, mpsc};

use crate::domain::ids::{RequestId, SaveId};
use crate::engine::commands::{ControlSignal, UiCommand};
use crate::engine::coordinator::{
    CoordinatorBackend, CoordinatorSendError, EngineCoordinator, MockCoordinatorBackend,
};
use crate::engine::events::EngineEnvelope;
use crate::engine::waker::UiWaker;

pub type BridgeSendError = CoordinatorSendError;

#[derive(Clone)]
pub struct EguiWaker(pub egui::Context);

impl UiWaker for EguiWaker {
    fn wake(&self) {
        self.0.request_repaint();
    }
}

pub struct UiBridge {
    coordinator: EngineCoordinator,
    evt_rx: mpsc::Receiver<EngineEnvelope>,
    current_generation: u64,
}

impl UiBridge {
    pub fn new(waker: Arc<dyn UiWaker>, backend: Arc<dyn CoordinatorBackend>) -> Self {
        let (coordinator, evt_rx) = EngineCoordinator::spawn(waker, backend);
        Self {
            coordinator,
            evt_rx,
            current_generation: 1,
        }
    }

    pub fn with_mock_backend(waker: Arc<dyn UiWaker>) -> Self {
        Self::new(waker, Arc::new(MockCoordinatorBackend::default()))
    }

    pub fn with_database_backend(
        waker: Arc<dyn UiWaker>,
        paths: crate::platform::paths::AppPaths,
        ai_provider: Arc<dyn crate::ai::provider::AiProvider>,
    ) -> Self {
        let backend = Arc::new(
            crate::engine::database_backend::DatabaseCoordinatorBackend::new(paths, ai_provider),
        );
        Self::new(waker, backend)
    }

    pub const fn current_generation(&self) -> u64 {
        self.current_generation
    }

    pub fn try_send_command(&self, cmd: UiCommand) -> Result<(), BridgeSendError> {
        self.coordinator.try_send_command(cmd)
    }

    /// Đổi provider AI của backend SQLite đang chạy mà không khởi động lại app.
    ///
    /// Trả `false` khi backend hiện tại không phải `DatabaseCoordinatorBackend`
    /// (ví dụ backend giả trong test) — khi đó người gọi chỉ báo "đã lưu tệp".
    pub fn swap_database_provider(
        &self,
        provider: Arc<dyn crate::ai::provider::AiProvider>,
    ) -> bool {
        let swap = |backend: &dyn CoordinatorBackend| {
            backend
                .as_any()
                .downcast_ref::<crate::engine::database_backend::DatabaseCoordinatorBackend>()
                .is_some_and(|db| db.replace_ai_provider_now(provider.clone()))
        };
        swap(self.coordinator.backend())
    }

    pub fn switch_save(&mut self, save_id: SaveId) -> Result<u64, BridgeSendError> {
        let next_generation = self.current_generation + 1;
        self.coordinator.try_send_command(UiCommand::LoadSave {
            save_id,
            target_generation: next_generation,
        })?;
        self.current_generation = next_generation;
        Ok(next_generation)
    }

    pub fn cancel_turn(
        &self,
        save_id: SaveId,
        request_id: RequestId,
    ) -> Result<(), BridgeSendError> {
        self.coordinator.send_control(ControlSignal::CancelTurn {
            save_id,
            request_id,
        })
    }

    pub fn shutdown(&mut self) {
        self.coordinator.shutdown();
    }

    pub fn drain_matching_events(&self) -> Vec<EngineEnvelope> {
        self.evt_rx
            .try_iter()
            .filter(|env| env.generation == self.current_generation)
            .collect()
    }
}

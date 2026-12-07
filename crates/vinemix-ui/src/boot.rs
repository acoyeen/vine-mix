//! Keep the first foreground window responsive during runtime validation and migration.
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

use eframe::egui;
use vinemix_ui::link::EngineLink;
use vinemix_ui::platform::{self, MessageKind};
use vinemix_ui::ui::{
    app::{App, Command},
    brand::Wordmark,
    theme,
};

type Finish = Box<dyn FnOnce(&egui::Context, Arc<EngineLink>, mpsc::Receiver<Command>) -> App>;

/// The startup work thread, kept so `main` can let it finish after the
/// window has gone.
#[derive(Clone, Default)]
pub struct Preparation(Arc<Mutex<Option<JoinHandle<()>>>>);

impl Preparation {
    fn set(&self, thread: JoinHandle<()>) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(thread);
    }

    /// Waits for startup work that is still running. A splash closed early
    /// must not end the process part-way through runtime extraction or
    /// workspace migration.
    pub fn wait(&self) {
        let thread = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

/// Runs `prepare` off the window thread. `wake` runs once it has ended,
/// whether it returned or panicked.
fn start<T: Send + 'static>(prepare: impl FnOnce() -> T + Send + 'static, wake: impl FnOnce() + Send + 'static) -> (mpsc::Receiver<T>, JoinHandle<()>) {
    struct Ended<T, W: FnOnce()> {
        result: Option<mpsc::Sender<T>>,
        wake: Option<W>,
    }
    impl<T, W: FnOnce()> Drop for Ended<T, W> {
        fn drop(&mut self) {
            // Close the channel before waking the window: woken by a panic,
            // it must find startup ended, not a result still to come.
            self.result = None;
            if let Some(wake) = self.wake.take() {
                wake();
            }
        }
    }
    let (sender, receiver) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut ended = Ended { result: Some(sender), wake: Some(wake) };
        let result = prepare();
        if let Some(sender) = ended.result.take() {
            let _ = sender.send(result);
        }
    });
    (receiver, thread)
}

pub struct BootWindow {
    prepared: mpsc::Receiver<Result<Arc<EngineLink>, String>>,
    /// Tray and second-launch requests, handed to the workspace once it exists.
    commands: Option<mpsc::Receiver<Command>>,
    finish: Option<Finish>,
    app: Option<App>,
    logo: Wordmark,
    painted: bool,
    exit_code: Arc<std::sync::atomic::AtomicI32>,
}

impl BootWindow {
    pub fn new(
        ctx: egui::Context,
        exit_code: Arc<std::sync::atomic::AtomicI32>,
        preparation: &Preparation,
        commands: mpsc::Receiver<Command>,
        prepare: impl FnOnce() -> Result<Arc<EngineLink>, String> + Send + 'static,
        finish: impl FnOnce(&egui::Context, Arc<EngineLink>, mpsc::Receiver<Command>) -> App + 'static,
    ) -> Self {
        theme::install(&ctx);
        let (prepared, thread) = start(prepare, move || ctx.request_repaint());
        preparation.set(thread);
        Self { prepared, commands: Some(commands), finish: Some(Box::new(finish)), app: None, logo: Wordmark::default(), painted: false, exit_code }
    }

    /// Startup, until the workspace exists or the window is closing.
    fn advance(&mut self, ctx: &egui::Context) {
        if self.finish.is_none() {
            return;
        }
        // The workspace is not there to act on these yet. A Quit left queued
        // until it opened would start the engine only to stop it again.
        while let Some(command) = self.commands.as_ref().and_then(|commands| commands.try_recv().ok()) {
            match command {
                Command::Show => ctx.send_viewport_cmd(egui::ViewportCommand::Focus),
                Command::SoundSettings => {
                    let _ = platform::shell_open("ms-settings:sound");
                }
                Command::Quit => {
                    self.finish = None;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
            }
        }
        if !self.painted {
            return;
        }
        let result = match self.prepared.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("Startup stopped before the engine was ready.".into()),
        };
        let (Some(finish), Some(commands)) = (self.finish.take(), self.commands.take()) else { return };
        match result {
            Ok(link) => self.app = Some(finish(ctx, link, commands)),
            Err(error) => {
                self.exit_code.store(1, std::sync::atomic::Ordering::Release);
                platform::message_box("VineMix · Could not open workspace", &error, MessageKind::Information);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

impl eframe::App for BootWindow {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.advance(ctx);
        if let Some(app) = &mut self.app {
            app.logic(ctx, frame);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if let Some(app) = &mut self.app {
            app.ui(ui, frame);
        } else {
            self.logo.paint_startup(ui, "Loading the audio engine…", 1.0);
            if !self.painted {
                self.painted = true;
                ui.ctx().request_repaint();
            }
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        if let Some(app) = &mut self.app {
            app.raw_input_hook(ctx, input);
        }
    }

    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        theme::WINDOW.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let Some(app) = &mut self.app {
            app.on_exit(gl);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::time::Duration;
    use vinemix_ui::mixer::MixerState;

    /// N-23: startup that panics still wakes the window, and the window
    /// then sees that startup has ended.
    #[test]
    fn startup_work_wakes_the_window_even_when_it_panics() {
        let (woken_sender, woken) = mpsc::channel();
        let (result, thread) = start(|| -> u32 { panic!("startup failed (expected in this test)") }, move || {
            let _ = woken_sender.send(());
        });
        woken.recv_timeout(Duration::from_secs(10)).expect("the window is woken");
        assert!(matches!(result.try_recv(), Err(mpsc::TryRecvError::Disconnected)), "the channel is closed before the wake");
        assert!(thread.join().is_err());
    }

    /// N-23: a window closed during startup does not cut the work short.
    #[test]
    fn a_window_closed_early_lets_startup_work_finish() {
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        let preparation = Preparation::default();
        let (_result, thread) = start(
            move || {
                std::thread::sleep(Duration::from_millis(150));
                flag.store(true, Ordering::Release);
            },
            || {},
        );
        preparation.set(thread);
        preparation.wait();
        assert!(done.load(Ordering::Acquire));
        preparation.wait();
    }

    /// N-23: Quit from the tray during startup closes the window now, and
    /// the workspace (and so the engine) is never started for it.
    #[test]
    fn quit_from_the_tray_during_startup_closes_the_window() {
        let ctx = egui::Context::default();
        let (release, held) = mpsc::channel::<()>();
        let (sender, commands) = mpsc::channel();
        let preparation = Preparation::default();
        let mut boot = BootWindow::new(
            ctx.clone(),
            Arc::new(AtomicI32::new(0)),
            &preparation,
            commands,
            move || {
                let _ = held.recv();
                Ok(EngineLink::preview(MixerState::new(true), Box::new(|| {})))
            },
            |_, _, _| panic!("the workspace opened after Quit"),
        );
        sender.send(Command::Show).unwrap();
        sender.send(Command::Quit).unwrap();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| boot.advance(ui.ctx()));
        output.textures_delta.clear();
        let sent = &output.viewport_output.get(&egui::ViewportId::ROOT).unwrap().commands;
        // egui adds its own theme command on a first frame.
        assert_eq!(sent[..2], [egui::ViewportCommand::Focus, egui::ViewportCommand::Close]);
        // Startup work that ends afterwards opens nothing.
        drop(release);
        preparation.wait();
        boot.painted = true;
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| boot.advance(ui.ctx()));
        assert!(boot.app.is_none());
    }
}

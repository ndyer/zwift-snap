//! Adapter connecting the launcher lifecycle to the Rust Wine implementation.

use crate::auth::AuthToken;
use crate::display::{configure_file, DisplayMode};
use crate::graphics::{self, Setting as GraphicsSetting};
use crate::inhibit::ScreenInhibitor;
use crate::install::{self, InstallConfig, InstallProgress, InstallTask, TaskState};
use crate::launch::{self, LaunchConfig};
use crate::logging::Logger;
use crate::orchestration::LauncherBackend;
use crate::process::run_output_timeout;
use crate::update;
use std::io::{self, ErrorKind};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

pub struct Runtime<'a> {
    pub install: InstallConfig<'a>,
    pub launch: LaunchConfig<'a>,
    pub logger: &'a Logger,
    pub display_mode: DisplayMode,
    pub graphics: GraphicsSetting,
    pub wait_for_window: bool,
    pub disable_egl: bool,
    pub progress: &'a (dyn Fn(InstallProgress) + Sync),
    /// The shared in-memory token, cleared by the forget-on-exit purge. Taken as
    /// `Arc` because the worker thread owns this runtime while the GUI holds the
    /// same token.
    pub auth: Option<Arc<AuthToken>>,
    /// The screensaver inhibitor for a fullscreen session, taken when the game
    /// starts and released in `cleanup`. It has to outlive `start`, which is why
    /// it lives here rather than in a local.
    pub(crate) inhibitor: Option<ScreenInhibitor>,
}

impl LauncherBackend for Runtime<'_> {
    type Error = io::Error;

    fn prepare(&mut self) -> io::Result<()> {
        if self.install.wine_prefix != self.launch.wine_prefix
            || self.install.install_dir != self.launch.install_dir
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "install and launch must use the same Wine prefix and Zwift installation",
            ));
        }
        if self.disable_egl {
            self.logger.info("Disabling EGL (using GLX instead)");
            let status = self.logger.run_inherited_output(
                Command::new(&self.install.tools.wine)
                    .env("WINEPREFIX", self.install.wine_prefix)
                    .args([
                        "reg.exe",
                        "add",
                        r"HKCU\Software\Wine\X11 Driver",
                        "/f",
                        "/v",
                        "UseEGL",
                        "/d",
                        "N",
                    ]),
            )?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "Failed to disable EGL ({status})"
                )));
            }
        }
        install::make_user_dirs_private(self.install.wine_prefix, self.logger)?;
        // Report the ANT+ stick and its serial-port plug next to the Bluetooth
        // plug the Settings dialog shows, so a missing stick or an unconnected
        // plug is visible in zwift.log rather than only inside the game.
        crate::ant::log_startup(self.logger);
        Ok(())
    }

    fn installed(&mut self) -> io::Result<bool> {
        if !self.install.install_dir.join("ZwiftApp.exe").is_file()
            || !self.install.install_dir.join("ZwiftLauncher.exe").is_file()
        {
            return Ok(false);
        }
        // The game tree alone is not enough: a prefix without the Wine
        // prerequisites (for example one restored from a game-assets cache) cannot
        // run the game, so reinstall rather than trust the executables.
        if let Some(proof) = install::missing_wine_prerequisite(self.install.wine_prefix) {
            self.logger.warning(&format!(
                "The wine prefix is missing a wine prerequisite ({proof}), reinstalling Zwift"
            ));
            return Ok(false);
        }
        Ok(true)
    }

    fn install(&mut self) -> io::Result<()> {
        install::install(&self.install, self.logger, &|event| (self.progress)(event))
    }

    fn update(&mut self) -> io::Result<()> {
        let progress = self.progress;
        let config = update::UpdateConfig {
            install_dir: self.install.install_dir,
            staging_dir: self.install.staging_dir,
            jobs: self.install.jobs,
            adaptive: self.install.adaptive,
            cdn_base: self.install.cdn_base,
        };
        update::update_if_needed(&config, self.logger, &|percent, message, rate| {
            // Nothing is downloaded while the served version is read, so the check
            // has no fraction and only names the status line. The transfer that
            // follows reports its percentage and rate on the game tile, which
            // therefore appears one step later than on a fresh install.
            let event = if message == update::CHECK_MESSAGE {
                InstallProgress::Task {
                    task: InstallTask::UpdateCheck,
                    state: TaskState::Running,
                }
            } else {
                InstallProgress::Task {
                    task: InstallTask::Game,
                    state: TaskState::Fraction {
                        percent: percent.min(99),
                        rate,
                    },
                }
            };
            progress(event)
        })
        .map(|_| ())
        .map_err(io::Error::other)
    }

    fn configure_display(&mut self) -> io::Result<()> {
        let user = install::resolve_wine_user(self.install.wine_prefix)?;
        let Some(user) = user else {
            self.logger
                .warning("Wine user directory not found; display mode cannot be set");
            return Ok(());
        };
        let prefs = user.join("AppData/Local/Zwift/prefs.xml");
        configure_file(&prefs, &self.display_mode)
            .map_err(|error| io::Error::other(error.to_string()))?;
        self.logger
            .info(&format!("Set Zwift display mode to {}", self.display_mode));
        Ok(())
    }

    fn configure_graphics(&mut self) -> io::Result<()> {
        // Never fail the launch over this: a profile the user did not get is
        // better than no game, and the game's own GPU table still applies.
        let originals = self.install.user_common.join("graphics");
        match graphics::apply(self.install.install_dir, &originals, self.graphics) {
            Ok(choice) => {
                self.logger.info(&format!("Graphics profile: {choice}"));
                Ok(())
            }
            Err(error) => {
                self.logger.warning(&format!(
                    "Failed to set the Zwift graphics profile ({error}); leaving it to the game"
                ));
                Ok(())
            }
        }
    }

    fn start(&mut self) -> io::Result<()> {
        // Taken before the game starts and held until cleanup: the desktop must not
        // blank while the user is riding, and Zwift itself never asks for this.
        self.inhibitor = Some(ScreenInhibitor::acquire(&self.display_mode, self.logger));
        let progress = self.progress;
        launch::start(
            &self.launch,
            self.logger,
            self.wait_for_window,
            &mut |_percent, message| {
                progress(InstallProgress::Launch {
                    message: message.to_string(),
                })
            },
        )
        .map(|_| ())
    }

    fn wait_for_exit(&mut self) -> io::Result<()> {
        launch::wait_for_exit(&self.launch, self.logger)
    }

    fn cleanup(&mut self) -> io::Result<()> {
        // Release before the wine server goes down so a failure below cannot leave
        // the screen inhibited.
        if let Some(mut inhibitor) = self.inhibitor.take() {
            inhibitor.release(self.logger);
        }

        // Check if we should forget the current session (user unchecked "Remember me")
        let accounts_file = self.install.user_common.join("accounts.json");
        if accounts_file.exists() {
            match std::fs::read_to_string(&accounts_file) {
                Ok(content) => {
                    match serde_json::from_str::<serde_json::Value>(&content) {
                        Ok(json) => {
                            // Check if forget_on_exit is true in the accounts.json
                            if json
                                .get("forget_on_exit")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false)
                            {
                                self.logger
                                    .info("Forget-on-exit flag found, cleaning up session data");

                                // Drop the in-memory token: a forgotten login was
                                // never persisted (NEVER-WRITE). The account's
                                // directory below holds its WebKit session, so
                                // removing it forgets the remembered login too.
                                let last_used_id = json.get("last_used").and_then(|v| v.as_str());
                                if let Some(auth) = self.auth.as_ref() {
                                    auth.clear();
                                }

                                // Remove the current account from the store
                                if let Some(last_used) = last_used_id {
                                    let account_dir =
                                        self.install.user_common.join("accounts").join(last_used);
                                    if account_dir.exists() {
                                        if let Err(e) = std::fs::remove_dir_all(&account_dir) {
                                            self.logger.warning(&format!(
                                                "Failed to remove account directory: {}",
                                                e
                                            ));
                                        } else {
                                            self.logger.info(&format!(
                                                "Removed account directory: {}",
                                                last_used
                                            ));
                                        }
                                    }

                                    // Update the accounts.json to remove the last_used reference and forget_on_exit flag
                                    let mut updated_json = json.clone();
                                    updated_json["last_used"] = serde_json::Value::Null;
                                    updated_json["forget_on_exit"] = serde_json::Value::Bool(false);

                                    // Filter out the removed account from the accounts list
                                    if let Some(accounts_array) = updated_json
                                        .get_mut("accounts")
                                        .and_then(|v| v.as_array_mut())
                                    {
                                        accounts_array.retain(|account| {
                                            account.get("id").and_then(|v| v.as_str()).unwrap_or("")
                                                != last_used
                                        });

                                        // Save the updated accounts.json
                                        if let Ok(updated_content) =
                                            serde_json::to_string_pretty(&updated_json)
                                        {
                                            if let Err(e) =
                                                std::fs::write(&accounts_file, updated_content)
                                            {
                                                self.logger.warning(&format!(
                                                    "Failed to update accounts.json: {}",
                                                    e
                                                ));
                                            } else {
                                                self.logger.info("Updated accounts.json to remove forgotten account");
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            self.logger
                                .warning(&format!("Failed to parse accounts.json: {}", e));
                        }
                    }
                }
                Err(e) => {
                    self.logger
                        .warning(&format!("Failed to read accounts.json: {}", e));
                }
            }
        }

        self.logger.info("Stopping wine server");
        let mut errors = Vec::new();
        let output = run_output_timeout(
            Command::new(&self.install.tools.wineserver)
                .env("WINEPREFIX", self.install.wine_prefix)
                .arg("-k"),
            Duration::from_secs(10),
        );
        let server_stopped = match output {
            Ok(output) if output.status.success() => true,
            Ok(output) => {
                errors.push(format!(
                    "wineserver -k failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
                false
            }
            Err(error) => {
                errors.push(format!("wineserver -k: {error}"));
                false
            }
        };
        if server_stopped {
            let output = run_output_timeout(
                Command::new(&self.install.tools.wineserver)
                    .env("WINEPREFIX", self.install.wine_prefix)
                    .arg("-w"),
                Duration::from_secs(10),
            );
            match output {
                Ok(output) if output.status.success() => {}
                Ok(output) => errors.push(format!(
                    "wineserver -w failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
                Err(error) => errors.push(format!("wineserver -w: {error}")),
            }
        }
        if let Err(error) = self.logger.finish_inherited_output() {
            errors.push(format!("Process output cleanup: {error}"));
        }
        if let Err(error) = install::cleanup_artifacts(
            self.install.wine_prefix,
            self.install.user_common,
            self.install.staging_dir,
        ) {
            errors.push(format!("Installer artifact cleanup: {error}"));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other(errors.join("; ")))
        }
    }
}

/// Default interval for the launch steps that poll for the game.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(feature = "gtk-ui"))]
    use crate::orchestration::{self, Failure, LauncherUi};
    use crate::wine_tools::Tools;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn script(path: &Path, contents: &str) {
        fs::write(path, format!("#!/bin/sh\nset -eu\n{contents}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Fabricate what the Wine prerequisites leave behind, so `installed()` is true.
    /// Kept in step with `install::WINE_PREREQUISITES`; the proof is the launcher's
    /// own marker, not the DLL (which wineboot also creates).
    fn write_wine_prerequisites(prefix: &Path) {
        let path = prefix.join(install::D3DCOMPILER_PROOF);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }

    #[cfg(not(feature = "gtk-ui"))]
    struct Headless {
        ready: bool,
    }

    #[cfg(not(feature = "gtk-ui"))]
    impl LauncherUi for Headless {
        fn failure(&mut self, failure: Failure, _: &str) -> bool {
            failure == Failure::Update
        }
        fn game_ready(&mut self) {
            self.ready = true;
        }
    }

    #[test]
    fn runs_installed_game_and_cleans_up_with_stub_wine() {
        let _lock = crate::SCRIPT_TEST_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("zwift-runtime-{}", std::process::id()));
        // A cancelled earlier run may have left this behind under a reused pid.
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let prefix = dir.join("prefix");
        let common = dir.join("common");
        let game = dir.join("game");
        let user = prefix.join("drive_c/users/tester/AppData/Local/Zwift");
        fs::create_dir_all(&user).unwrap();
        fs::create_dir(&common).unwrap();
        fs::create_dir(&game).unwrap();
        write_wine_prerequisites(&prefix);
        for name in ["ZwiftLauncher.exe", "ZwiftApp.exe"] {
            fs::write(game.join(name), "").unwrap();
        }
        fs::write(
            game.join("Zwift_ver_cur.xml"),
            "<Zwift version=\"1.124.0\" sversion=\"1.124.0 x\" manifest=\"manifest.xml\"/>",
        )
        .unwrap();
        fs::write(user.join("prefs.xml"), "<ZWIFT><CONFIG/></ZWIFT>").unwrap();
        // A prefix installed by an older launcher; the cleanup reclaims it.
        fs::write(common.join("ZwiftSetup.exe"), "old setup").unwrap();
        // The game is up to date, so the update transfers nothing: serve the same
        // version from a local CDN.
        let cdn = dir.join("cdn");
        crate::test_support::write_cdn(
            &cdn,
            "1.124.0",
            &[("ZwiftApp.exe", ""), ("ZwiftLauncher.exe", "")],
        );
        // The snap's zwsnap-helpers part, copied into the game directory by
        // the launch step.
        let shim = dir.join("snap/bin/ZwiftLauncher.exe");
        fs::create_dir_all(shim.parent().unwrap()).unwrap();
        fs::write(&shim, "shim").unwrap();
        let ant_shim = dir.join("snap/bin/libusb0.dll");
        fs::write(&ant_shim, "ant").unwrap();
        let tools = Tools {
            wine: dir.join("wine"),
            winepath: dir.join("winepath"),
            wineserver: dir.join("wineserver"),
            cabextract: dir.join("cabextract"),
        };
        script(&tools.winepath, "printf 'C:\\\\Zwift\\n'");
        script(
            &tools.wineserver,
            &format!(
                "if [ \"$1\" = -k ]; then echo stopped >> '{0}/calls'; fi\n\
                 if [ \"$1\" = -w ]; then\n\
                   i=0; while [ ! -f '{0}/game-done' ]; do\n\
                     i=$((i + 1)); [ \"$i\" -lt 200 ] || exit 1; sleep 0.05;\n\
                   done\n\
                 fi",
                dir.display()
            ),
        );
        script(
            &tools.wine,
            &format!(
                "case \"$1\" in\n\
                 start) (i=0; while [ ! -f '{0}/game-release' ]; do\n\
                      i=$((i + 1)); if [ \"$i\" -ge 200 ]; then : > '{0}/timed-out'; exit 1; fi; sleep 0.05;\n\
                    done; printf 'game descendant output\\n'; : > '{0}/game-done') & ;;\n\
                 tasklist) case \"$5\" in\n\
                   *ZwiftApp.exe) : > '{0}/game-release'; if [ ! -f '{0}/seen' ]; then : > '{0}/seen'; printf 'PID: 42\\n'; fi;;\n\
                 esac;;\n\
                 taskkill) :;;\n\
                 *) exit 1;;\n\
                 esac",
                dir.display()
            ),
        );
        let logger = Logger::new(dir.join("log"), 0, false);
        logger.init().unwrap();
        let streamed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let streamed_sink = streamed.clone();
        logger.add_raw_sink(move |bytes| streamed_sink.lock().unwrap().extend_from_slice(bytes));
        let events = std::sync::Mutex::new(Vec::new());
        #[cfg(feature = "gtk-ui")]
        let (sender, receiver) = std::sync::mpsc::channel();
        #[cfg(feature = "gtk-ui")]
        let mut ui = crate::gui::WorkerUi::new(sender);
        #[cfg(feature = "gtk-ui")]
        let progress_ui = ui.clone();
        let progress = |event: InstallProgress| {
            #[cfg(feature = "gtk-ui")]
            progress_ui.progress(event.clone());
            events.lock().unwrap().push(event);
        };
        let window = dir.join("window.exe");
        let wineboot = dir.join("wineboot");
        let staging = common.join("download");
        let cdn_base = format!("file://{}", cdn.display());
        let prerequisites_base = format!("file://{}", dir.join("prerequisites").display());
        let install = InstallConfig {
            wine_prefix: &prefix,
            user_common: &common,
            install_dir: &game,
            staging_dir: &staging,
            launcher_shim: &shim,
            wineboot: &wineboot,
            prerequisites_base: &prerequisites_base,
            prerequisites_expect: install::d3dcompiler_expect(),
            tools: &tools,
            cdn_base: &cdn_base,
            jobs: 2,
            adaptive: None,
        };
        let launch = LaunchConfig {
            wine_prefix: &prefix,
            install_dir: &game,
            launcher_shim: &shim,
            ant_shim: &ant_shim,
            wait_for_window: &window,
            tools: &tools,
            game_args: &[],
            token: None,
            startup_attempts: 1,
            startup_interval: Duration::ZERO,
            game_poll_interval: Duration::ZERO,
        };
        let mut runtime = Runtime {
            install,
            launch,
            logger: &logger,
            display_mode: DisplayMode::Windowed {
                width: 1280,
                height: 720,
            },
            graphics: GraphicsSetting::GameDefault,
            wait_for_window: false,
            disable_egl: false,
            inhibitor: None,
            auth: None,
            progress: &progress,
        };
        #[cfg(not(feature = "gtk-ui"))]
        let mut ui = Headless { ready: false };
        #[cfg(not(feature = "gtk-ui"))]
        orchestration::run(&mut runtime, &mut ui).unwrap();
        #[cfg(not(feature = "gtk-ui"))]
        assert!(ui.ready);
        #[cfg(feature = "gtk-ui")]
        {
            let received = std::thread::scope(|scope| {
                scope.spawn(|| crate::gui::run_controller(&mut runtime, &mut ui));
                let mut received = Vec::new();
                loop {
                    let event = receiver
                        .recv()
                        .expect("controller stopped without a result");
                    if let crate::gui::Event::Failure {
                        ref detail,
                        ref decision,
                        ..
                    } = event
                    {
                        eprintln!("Unexpected runtime failure in test: {detail}");
                        decision.send(false).unwrap();
                    }
                    if let crate::gui::Event::LoginRequired { ref decision } = event {
                        decision.send(true).unwrap();
                    }
                    let finished = matches!(event, crate::gui::Event::Finished(_));
                    received.push(event);
                    if finished {
                        break;
                    }
                }
                received
            });
            assert!(received.iter().any(|event| matches!(
                event,
                crate::gui::Event::Progress(InstallProgress::Launch { .. })
            )));
            assert!(received
                .iter()
                .any(|event| matches!(event, crate::gui::Event::GameReady)));
            match received.last() {
                Some(crate::gui::Event::Finished(result)) => {
                    result.as_ref().expect("controller failed");
                }
                _ => panic!("controller stopped without a result"),
            }
        }
        assert!(fs::read_to_string(user.join("prefs.xml"))
            .unwrap()
            .contains("<USER_RESOLUTION_PREF>1280x720</USER_RESOLUTION_PREF>"));
        assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), "stopped\n");
        let output = fs::read_to_string(logger.path()).unwrap();
        assert!(output.contains("game descendant output"));
        let streamed = streamed.lock().unwrap();
        assert!(streamed
            .windows(b"game descendant output".len())
            .any(|window| window == b"game descendant output"));
        assert!(!dir.join("timed-out").exists());
        assert!(!common.join("ZwiftSetup.exe").exists());
        assert_eq!(
            fs::read_to_string(game.join("ZwiftLauncher.exe")).unwrap(),
            "shim"
        );
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, InstallProgress::Launch { .. })));
        fs::remove_dir_all(dir).unwrap();
    }
}

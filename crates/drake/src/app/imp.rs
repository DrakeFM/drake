use gtk4::gio::prelude::ApplicationCommandLineExt;
use gtk4::glib;
use gtk4::subclass::prelude::*;

#[derive(Default)]
pub struct DrakeApp;

#[glib::object_subclass]
impl ObjectSubclass for DrakeApp {
    const NAME: &'static str = "DrakeApp";
    type Type = super::DrakeApp;
    type ParentType = gtk4::Application;
}

impl ObjectImpl for DrakeApp {}

impl ApplicationImpl for DrakeApp {
    fn shutdown(&self) {
        crate::window::teardown_all(glib::object::Cast::upcast_ref(&*self.obj()));
        self.parent_shutdown();
    }

    fn command_line(&self, command_line: &gtk4::gio::ApplicationCommandLine) -> glib::ExitCode {
        use crate::adapters::cli::{parse, CliAction, USAGE};

        crate::perf::mark("command-line");
        let app = self.obj();
        let argv = command_line.arguments();

        match parse(&argv) {
            CliAction::Open {
                path,
                extra,
                open_token,
                ..
            } => {
                if let Some(token) = open_token {
                    crate::app::set_open_token(token);
                }
                let id = app.dispatch_open(path);
                if !extra.is_empty() {
                    let ignored = extra
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join(", ");
                    tracing::warn!(window_id = ?id, "ignored extra arguments: {ignored}");
                }
                glib::ExitCode::SUCCESS
            }
            CliAction::FileManager1 => {
                app.serve_file_manager1();
                glib::ExitCode::SUCCESS
            }
            CliAction::PrintHelp => {
                println!("{USAGE}");
                glib::ExitCode::SUCCESS
            }
            CliAction::PrintVersion => {
                println!("{}", crate::version::marker());
                glib::ExitCode::SUCCESS
            }
            CliAction::PrintDaemonProtocol => {
                println!("{}", crate::core::ipc::DAEMON_PROTOCOL);
                glib::ExitCode::SUCCESS
            }
            CliAction::Error(msg) => {
                eprintln!("drake: {msg}");
                eprintln!("{USAGE}");
                glib::ExitCode::FAILURE
            }
            CliAction::Helper(mode) => {
                eprintln!(
                    "drake: {} is an internal helper, not an app command",
                    mode.flag()
                );
                glib::ExitCode::FAILURE
            }
            CliAction::PreviewSession(_) => {
                eprintln!("drake: --preview-session is an internal helper, not an app command");
                glib::ExitCode::FAILURE
            }
            CliAction::PdfSession(_) => {
                eprintln!("drake: --pdf-session is an internal helper, not an app command");
                glib::ExitCode::FAILURE
            }
        }
    }
}

impl GtkApplicationImpl for DrakeApp {}

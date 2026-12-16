//! The main window: the meetings on the left; on the right, getting ready,
//! recording, writing the transcript, and reading it.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use minutes_engine::audio::{self, Source};
use minutes_engine::calls::{self, Change, Tracker};
use minutes_engine::export::Format;
use minutes_engine::live::{Preview, Update};
use minutes_engine::meeting;
use minutes_engine::review;
use minutes_engine::session::{self, Note};
use minutes_engine::summary;
use minutes_engine::teams;
use minutes_engine::transcribe::{self, Abort, CANCELLED, Event, LANGUAGES, Segment, Transcript};

/// A recording in progress.
pub struct Recording {
    staging: PathBuf,
    note: Note,
    /// Recorded time before the current stretch, pauses left out.
    before: Duration,
    /// When the current stretch started; None while paused.
    since: Option<Instant>,
    /// Who Teams showed speaking, on the recording's own clock, to name the
    /// other side's lines.
    speaking: Vec<(i64, Vec<String>)>,
}

/// What Teams showed during a recording.
#[derive(Default)]
pub struct TeamsSeen {
    /// You are muted in Teams now.
    pub muted: bool,
    /// Your name in Teams.
    pub me: Option<String>,
    /// Everyone else seen in the call.
    pub others: BTreeSet<String>,
    /// Teams said at its last read that you are in a call.
    pub in_call: bool,
}

impl TeamsSeen {
    /// The name of the other side, when a single person was there.
    fn other(&self) -> Option<&str> {
        (self.others.len() == 1)
            .then(|| self.others.iter().next().map(String::as_str))
            .flatten()
    }
}

impl Recording {
    fn elapsed(&self) -> Duration {
        self.before + self.since.map_or(Duration::ZERO, |s| s.elapsed())
    }
}

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(file = "window.ui")]
    pub struct MinutesWindow {
        #[template_child]
        pub toasts: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub split_view: TemplateChild<adw::NavigationSplitView>,
        #[template_child]
        pub sidebar_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub meetings: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub content_page: TemplateChild<adw::NavigationPage>,
        #[template_child]
        pub copy_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub meeting_menu: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub recovery_banner: TemplateChild<adw::Banner>,
        #[template_child]
        pub review_banner: TemplateChild<adw::Banner>,
        #[template_child]
        pub pages: TemplateChild<gtk::Stack>,
        #[template_child]
        pub title_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub language_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub ready_mic_level: TemplateChild<gtk::LevelBar>,
        #[template_child]
        pub ready_system_level: TemplateChild<gtk::LevelBar>,
        #[template_child]
        pub mic_level: TemplateChild<gtk::LevelBar>,
        #[template_child]
        pub system_level: TemplateChild<gtk::LevelBar>,
        #[template_child]
        pub recording_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub pause_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub mute_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub transcribing_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub progress: TemplateChild<gtk::ProgressBar>,
        #[template_child]
        pub transcript: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub meeting_switcher: TemplateChild<adw::ViewSwitcher>,
        #[template_child]
        pub meeting_views: TemplateChild<adw::ViewStack>,
        #[template_child]
        pub summary_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub summary_offer: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub summary_progress: TemplateChild<gtk::ProgressBar>,
        #[template_child]
        pub summary_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub notes_view: TemplateChild<gtk::TextView>,
        #[template_child]
        pub live_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub live_scroller: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub live_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub preview_actions: TemplateChild<gtk::Box>,

        /// The mic and the computer audio, listened to while the window is
        /// shown (the meters show that both arrive before anything is
        /// recorded) or a recording goes on; closed otherwise, so the
        /// microphone is not in use while Minutes waits in the background.
        pub sources: RefCell<Option<(Source, Source)>>,
        pub recording: RefCell<Option<Recording>>,
        pub abort: RefCell<Option<Abort>>,
        /// Where the transcript's progress arrives; Cancel ends the wait
        /// through it, even when whisper is stuck where it cannot see `abort`.
        pub progress_events: RefCell<Option<async_channel::Sender<Event>>>,
        /// The transcript on screen, for Copy.
        pub markdown: RefCell<String>,
        /// The folder of the meeting on screen.
        pub shown: RefCell<Option<PathBuf>>,
        /// What plays a word being checked.
        pub player: RefCell<Option<gtk::MediaFile>>,
        /// Calls seen in the PipeWire graph, to offer recording them.
        pub calls: RefCell<Tracker>,
        /// The preview written while recording, and its lines so far.
        pub preview: RefCell<Option<Preview>>,
        pub live: RefCell<Vec<Segment>>,
        /// The sentence still being said on each side: (speaker, start in ms,
        /// text, its row), always at the bottom of the preview.
        pub drafts: RefCell<Vec<(&'static str, i64, String, gtk::ListBoxRow)>>,
        /// The preview saved at Stop, for Copy and Open.
        pub preview_file: RefCell<Option<PathBuf>>,
        /// Your microphone muted with the Mute button.
        pub muted_here: Cell<bool>,
        /// Your microphone has sent nothing for a while during the recording.
        pub mic_silent: Cell<bool>,
        /// What Teams showed during this recording.
        pub teams: RefCell<TeamsSeen>,
        /// The meeting whose summary is being written, and how to stop it.
        pub summarizing: RefCell<Option<(PathBuf, Abort)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MinutesWindow {
        const NAME: &'static str = "MinutesWindow";
        type Type = super::MinutesWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MinutesWindow {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().setup();
        }
    }

    impl WidgetImpl for MinutesWindow {}
    impl WindowImpl for MinutesWindow {
        fn close_request(&self) -> glib::Propagation {
            // Closing while recording would lose nothing (the raw audio stays
            // for recovery), but it would surprise: stop first.
            if self.recording.borrow().is_some() || self.abort.borrow().is_some() {
                self.obj()
                    .toast(&gettext("Stop the recording before closing"));
                return glib::Propagation::Stop;
            }
            // In the background, Minutes stays to notice calls; the window
            // only goes out of sight, and the microphone is let go.
            if crate::BACKGROUND.load(Ordering::Relaxed) {
                self.obj().set_visible(false);
                self.obj().release_sources();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }
    }
    impl ApplicationWindowImpl for MinutesWindow {}
    impl AdwApplicationWindowImpl for MinutesWindow {}
}

glib::wrapper! {
    pub struct MinutesWindow(ObjectSubclass<imp::MinutesWindow>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
                    gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl MinutesWindow {
    pub fn new(app: &adw::Application) -> Self {
        glib::Object::builder().property("application", app).build()
    }

    fn setup(&self) {
        let imp = self.imp();
        let names: Vec<String> = LANGUAGES
            .iter()
            .map(|(code, _)| language_name(code))
            .collect();
        imp.language_row.set_model(Some(&gtk::StringList::new(
            &names.iter().map(String::as_str).collect::<Vec<_>>(),
        )));

        // The notes go to the recording's folder as they are typed: a crash
        // loses none of them, and the transcript finds them there.
        let weak = self.downgrade();
        imp.notes_view.buffer().connect_changed(move |buffer| {
            let Some(win) = weak.upgrade() else {
                return;
            };
            let Some(staging) = win
                .imp()
                .recording
                .borrow()
                .as_ref()
                .map(|r| r.staging.clone())
            else {
                return;
            };
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            if let Err(e) = session::write_notes(&staging, &text) {
                minutes_engine::warn(format!("could not keep the notes: {e}"));
            }
        });

        let action = |name: &str, run: fn(&MinutesWindow)| {
            gio::ActionEntry::builder(name)
                .activate(move |win: &MinutesWindow, _, _| run(win))
                .build()
        };
        self.add_action_entries([
            action("record", Self::record),
            action("pause", Self::toggle_pause),
            action("stop", Self::stop),
            action("cancel", Self::cancel),
            action("copy", Self::copy),
            action("new", Self::show_ready),
            action("open-folder", Self::open_folder),
            action("copy-preview", Self::copy_preview),
            action("mute-mic", Self::toggle_mute),
            action("recover", Self::ask_recovery),
            action("open-preview", Self::open_preview),
            action("summarize", Self::summarize_shown),
            action("preferences", Self::show_preferences),
            action("open-meeting-folder", Self::open_meeting_folder),
            action("delete-meeting", Self::ask_delete_meeting),
            action("rename-meeting", Self::ask_rename_meeting),
            action("cancel-summary", Self::cancel_summary),
            action("review", Self::review_words),
        ]);
        // Write a summary again, with the writer named: `local`, `claude`...
        self.add_action_entries([gio::ActionEntry::builder("rewrite-summary")
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(|win: &MinutesWindow, _, key| {
                let writer = key
                    .and_then(|k| k.str())
                    .and_then(summary::Writer::from_key);
                if let (Some(writer), Some(dir)) = (writer, win.imp().shown.borrow().clone()) {
                    win.summarize(&dir, writer);
                }
            })
            .build()]);
        // The meeting's menu goes with its Copy button.
        imp.copy_button
            .bind_property("visible", &*imp.meeting_menu, "visible")
            .sync_create()
            .build();
        self.set_busy(false);

        self.connect_map(|win| {
            win.sources();
        });
        let weak = self.downgrade();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(win) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            win.tick();
            glib::ControlFlow::Continue
        });

        let weak = self.downgrade();
        imp.meetings.connect_row_activated(move |_, row| {
            if let Some(win) = weak.upgrade()
                && let Some(dir) = unsafe { row.data::<PathBuf>("dir") }
            {
                let dir = unsafe { dir.as_ref() }.clone();
                win.show_meeting(&dir);
            }
        });
        self.load_meetings();
        self.offer_recovery();
        self.watch_calls();
    }

    /// Looks at the PipeWire graph every few seconds for an app in a call,
    /// and offers to record it; offers to stop when a call being recorded ends.
    fn watch_calls(&self) {
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            loop {
                let dump = gio::spawn_blocking(|| {
                    let out = std::process::Command::new("pw-dump").output().ok()?;
                    serde_json::from_slice::<serde_json::Value>(&out.stdout).ok()
                })
                .await
                .ok()
                .flatten();
                let Some(win) = weak.upgrade() else {
                    return;
                };
                let Some(dump) = dump else {
                    minutes_engine::warn(
                        "pw-dump is missing or failed; calls will not be detected",
                    );
                    return;
                };
                let now = glib::monotonic_time() as f64 / 1e6;
                let changes = win
                    .imp()
                    .calls
                    .borrow_mut()
                    .update(now, &calls::calls_in(&dump));
                for change in changes {
                    win.call_changed(change);
                }
                drop(win);
                glib::timeout_future_seconds(3).await;
            }
        });
    }

    /// The call being recorded has ended: stop, and say so. `why` goes to
    /// the journal, so a recording stopped too soon can be explained.
    fn call_over(&self, name: &str, why: &str) {
        let Some(app) = self.application() else {
            return;
        };
        if self.imp().recording.borrow().is_none() {
            return;
        }
        minutes_engine::warn(format!("recording stopped on its own: {why}"));
        self.stop();
        let notification = gio::Notification::new(&gettext("Recording stopped"));
        notification.set_body(Some(
            &gettext("The call in %s ended; the transcript is being written.").replace("%s", name),
        ));
        app.send_notification(Some("call"), &notification);
    }

    fn call_changed(&self, change: Change) {
        let Some(app) = self.application() else {
            return;
        };
        let recording = self.imp().recording.borrow().is_some();
        match change {
            Change::Started(_, name) if !recording => {
                let notification =
                    gio::Notification::new(&gettext("Call in %s").replace("%s", &name));
                notification.set_body(Some(&gettext(
                    "Record it with Minutes? Tell the others first.",
                )));
                notification.add_button(&gettext("Record"), "app.record");
                app.send_notification(Some("call"), &notification);
            }
            // A call waiting in silence, or muted, can close its audio for a
            // while: when Teams says the call goes on, it goes on.
            Change::Ended(_, name) if recording && self.imp().teams.borrow().in_call => {
                minutes_engine::warn(format!(
                    "{name} closed its audio, but Teams is still in the call: recording goes on"
                ));
            }
            Change::Ended(_, name) if recording => {
                self.call_over(&name, &format!("{name} had no call audio for 15 s"))
            }
            Change::Ended(..) => app.withdraw_notification("call"),
            Change::Started(..) => {}
        }
    }

    /// Tells the outside (the Shell extension, over D-Bus) what Minutes is
    /// doing: `app.status` holds (state, seconds, progress). While recording,
    /// the seconds are the Unix time the recording would have started without
    /// its pauses, so a clock can run from it; while paused, the time recorded.
    fn publish(&self, state: &str, seconds: i64, progress: f64) {
        let Some(action) = self
            .application()
            .and_then(|app| app.lookup_action("status"))
            .and_downcast::<gio::SimpleAction>()
        else {
            return;
        };
        let status = (state, seconds, progress).to_variant();
        if action.state().as_ref() != Some(&status) {
            action.set_state(&status);
        }
    }

    /// The mic and the computer audio, started when they are not listened to yet.
    fn sources(&self) -> (Source, Source) {
        self.imp()
            .sources
            .borrow_mut()
            .get_or_insert_with(|| {
                (
                    Source::spawn("@DEFAULT_SOURCE@"),
                    Source::spawn("@DEFAULT_MONITOR@"),
                )
            })
            .clone()
    }

    /// Lets the microphone and the computer audio go, unless a recording needs them.
    fn release_sources(&self) {
        if self.imp().recording.borrow().is_some() {
            return;
        }
        if let Some((mic, system)) = self.imp().sources.borrow_mut().take() {
            mic.stop();
            system.stop();
        }
    }

    fn toast(&self, message: &str) {
        self.imp().toasts.add_toast(adw::Toast::new(message));
    }

    /// Recording or transcribing: nothing else may start meanwhile.
    fn set_busy(&self, busy: bool) {
        let recording = self.imp().recording.borrow().is_some();
        let transcribing = self.imp().abort.borrow().is_some();
        for (name, enabled) in [
            ("record", !busy),
            ("new", !busy),
            ("recover", !busy),
            ("pause", recording),
            ("stop", recording),
            ("mute-mic", recording),
            ("cancel", transcribing),
        ] {
            if let Some(action) = self.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                action.set_enabled(enabled);
            }
        }
        self.imp().meetings.set_sensitive(!busy);
    }

    /// The meters and the clock, twenty times a second.
    fn tick(&self) {
        let imp = self.imp();
        let Some((mic, system)) = imp.sources.borrow().clone() else {
            return;
        };
        let (mic, system) = (
            audio::to_meter(mic.recent_peak(3)),
            audio::to_meter(system.recent_peak(3)),
        );
        for (bar, value) in [
            (&imp.ready_mic_level, mic),
            (&imp.mic_level, mic),
            (&imp.ready_system_level, system),
            (&imp.system_level, system),
        ] {
            bar.set_value(value);
        }
        if let Some(recording) = imp.recording.borrow().as_ref() {
            imp.recording_page
                .set_title(&clock(recording.elapsed().as_secs()));
        }
        // A headset asleep or taken off sends nothing at all; say so while
        // recording, since the track then only gets silence.
        let silent = imp.recording.borrow().is_some()
            && imp
                .sources
                .borrow()
                .as_ref()
                .is_some_and(|(mic, _)| mic.silent_for() > Duration::from_secs(5));
        if silent != imp.mic_silent.get() {
            imp.mic_silent.set(silent);
            self.describe_recording();
        }
    }

    fn show_ready(&self) {
        let imp = self.imp();
        imp.shown.borrow_mut().take();
        imp.review_banner.set_revealed(false);
        imp.pages.set_visible_child_name("ready");
        imp.content_page.set_title(&gettext("New Recording"));
        imp.copy_button.set_visible(false);
        imp.meetings.unselect_all();
        imp.split_view.set_show_content(true);
    }

    fn language(&self) -> &'static str {
        LANGUAGES
            .get(self.imp().language_row.selected() as usize)
            .map_or("auto", |(code, _)| code)
    }

    fn record(&self) {
        let imp = self.imp();
        if imp.recording.borrow().is_some() {
            return;
        }
        let (mic, system) = self.sources();
        let now = glib::DateTime::now_local().ok();
        let title = match imp.title_row.text().trim() {
            "" => now
                .as_ref()
                .and_then(|t| t.format(&gettext("Meeting %H:%M")).ok())
                .map_or_else(|| gettext("Meeting"), |s| s.to_string()),
            typed => typed.to_owned(),
        };
        let started_at = now.map_or(0, |t| t.to_unix());
        let note = Note {
            title: title.clone(),
            started_at,
            format: Format::Mono,
            language: self.language().to_owned(),
            names: Vec::new(),
        };
        let staging = session::staging_root().join(started_at.to_string());
        let (mic_raw, system_raw) = session::raw_tracks(&staging);
        let started = session::private_dir(&session::staging_root(), &staging)
            .and_then(|_| mic.start_recording(&mic_raw))
            .and_then(|_| system.start_recording(&system_raw))
            .and_then(|_| note.write(&staging));
        if let Err(e) = started {
            mic.stop_recording();
            system.stop_recording();
            self.toast(&format!("{}: {e}", gettext("Could not start recording")));
            return;
        }
        imp.muted_here.set(false);
        imp.notes_view.buffer().set_text("");
        // The preview needs the GPU the summary is on: the summary can be
        // written again later.
        self.cancel_summary();
        // Your name carries over from one call to the next.
        let me = imp.teams.borrow().me.clone();
        *imp.teams.borrow_mut() = TeamsSeen {
            me,
            ..TeamsSeen::default()
        };
        self.apply_mute();
        // The last call's names are not this one's.
        minutes_engine::glossary::set_names(&[]);
        self.start_preview(&staging, &note.language);
        *imp.recording.borrow_mut() = Some(Recording {
            staging,
            note,
            before: Duration::ZERO,
            since: Some(Instant::now()),
            speaking: Vec::new(),
        });
        self.publish("recording", glib::real_time() / 1_000_000, 0.0);
        self.watch_teams();
        imp.content_page.set_title(&title);
        imp.pause_button.set_label(&gettext("_Pause"));
        imp.recording_page
            .set_description(Some(&gettext("Recording")));
        imp.pages.set_visible_child_name("recording");
        self.set_busy(true);
    }

    fn toggle_pause(&self) {
        let imp = self.imp();
        let Some((mic, system)) = imp.sources.borrow().clone() else {
            return;
        };
        let mut guard = imp.recording.borrow_mut();
        let Some(recording) = guard.as_mut() else {
            return;
        };
        let paused = match recording.since.take() {
            Some(since) => {
                recording.before += since.elapsed();
                true
            }
            None => {
                recording.since = Some(Instant::now());
                false
            }
        };
        mic.set_paused(paused);
        system.set_paused(paused);
        let recorded = recording.elapsed().as_secs() as i64;
        if paused {
            self.publish("paused", recorded, 0.0);
        } else {
            self.publish("recording", glib::real_time() / 1_000_000 - recorded, 0.0);
        }
        imp.pause_button.set_label(&if paused {
            gettext("_Resume")
        } else {
            gettext("_Pause")
        });
        drop(guard);
        self.describe_recording();
    }

    /// The line under the clock: paused, muted, or a microphone sending nothing.
    fn describe_recording(&self) {
        let imp = self.imp();
        let Some(paused) = imp.recording.borrow().as_ref().map(|r| r.since.is_none()) else {
            return;
        };
        let muted = imp.muted_here.get() || imp.teams.borrow().muted;
        let text = if paused {
            gettext("Paused")
        } else if imp.muted_here.get() {
            gettext("Recording, your microphone muted")
        } else if muted {
            gettext("Recording, your microphone muted as in Teams")
        } else if imp.mic_silent.get() {
            gettext("Recording, but your microphone sends nothing: a headset asleep or taken off?")
        } else {
            gettext("Recording")
        };
        imp.recording_page.set_description(Some(&text));
    }

    fn stop(&self) {
        let imp = self.imp();
        let Some(recording) = imp.recording.borrow_mut().take() else {
            return;
        };
        if let Some((mic, system)) = imp.sources.borrow().clone() {
            mic.stop_recording();
            system.stop_recording();
            mic.set_paused(false);
            system.set_paused(false);
            mic.set_muted(false);
        }
        self.publish_mute(false);
        if !self.is_visible() {
            self.release_sources();
        }
        self.write_up(recording);
    }

    /// Recordings a crash, a logout or a power cut left unfinished, oldest
    /// first; not the one being recorded now.
    fn unfinished(&self) -> Vec<PathBuf> {
        let current = self
            .imp()
            .recording
            .borrow()
            .as_ref()
            .map(|r| r.staging.clone());
        session::unfinished(&session::staging_root())
            .into_iter()
            .filter(|dir| Some(dir) != current.as_ref())
            .collect()
    }

    /// Says when a recording was left unfinished: a banner, and a
    /// notification when Minutes waits in the background.
    fn offer_recovery(&self) {
        let imp = self.imp();
        let Some(dir) = self.unfinished().into_iter().next() else {
            imp.recovery_banner.set_revealed(false);
            return;
        };
        let minutes = (session::raw_duration(&dir) + 59) / 60;
        imp.recovery_banner.set_title(
            &gettext("An interrupted recording was found (%s min)")
                .replace("%s", &minutes.to_string()),
        );
        imp.recovery_banner.set_revealed(true);
        if !self.is_visible()
            && let Some(app) = self.application()
        {
            let notification =
                gio::Notification::new(&gettext("An interrupted recording was found"));
            notification.set_body(Some(&gettext(
                "Open Minutes to write its transcript or delete it.",
            )));
            app.send_notification(Some("recovery"), &notification);
        }
    }

    fn ask_recovery(&self) {
        let Some(dir) = self.unfinished().into_iter().next() else {
            self.offer_recovery();
            return;
        };
        let note = Note::read(&dir);
        let title = note
            .as_ref()
            .map_or_else(|| gettext("Recovered Recording"), |n| n.title.clone());
        let minutes = (session::raw_duration(&dir) + 59) / 60;
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Recover the interrupted recording?")),
            Some(&format!("{title}, {minutes} min")),
        );
        dialog.add_responses(&[
            ("later", &gettext("_Later")),
            ("delete", &gettext("_Delete")),
            ("recover", &gettext("_Recover")),
        ]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("recover", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("recover"));
        dialog.set_close_response("later");
        let weak = self.downgrade();
        dialog.connect_response(None, move |_, response| {
            let Some(win) = weak.upgrade() else {
                return;
            };
            match response {
                "recover" => win.recover(dir.clone(), note.clone()),
                "delete" => {
                    let _ = std::fs::remove_dir_all(&dir);
                    win.toast(&gettext("Interrupted recording deleted"));
                    win.offer_recovery();
                }
                _ => {}
            }
        });
        dialog.present(Some(self));
    }

    /// Writes up a recording found interrupted, as if it had just been stopped.
    fn recover(&self, staging: PathBuf, note: Option<Note>) {
        let imp = self.imp();
        if imp.recording.borrow().is_some() || imp.abort.borrow().is_some() {
            self.toast(&gettext("Finish the current recording first"));
            return;
        }
        // Without its note (a crash right at the start), the folder's name
        // is the time it started.
        let note = note.unwrap_or_else(|| Note {
            title: gettext("Recovered Recording"),
            started_at: staging
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| glib::real_time() / 1_000_000),
            format: Format::Mono,
            language: "auto".into(),
            names: Vec::new(),
        });
        imp.recovery_banner.set_revealed(false);
        imp.content_page.set_title(&note.title);
        imp.split_view.set_show_content(true);
        self.write_up(Recording {
            staging,
            note,
            before: Duration::ZERO,
            since: None,
            // Found after a crash: who spoke then is not known.
            speaking: Vec::new(),
        });
    }

    /// Saves the audio of a recording and writes its transcript, showing how
    /// far it is: after Stop, or for a recording found interrupted.
    fn write_up(&self, recording: Recording) {
        let imp = self.imp();
        let abort = Abort::default();
        *imp.abort.borrow_mut() = Some(abort.clone());
        self.set_busy(true);
        imp.progress.set_fraction(0.0);
        imp.progress.set_text(Some(&gettext("Saving the audio")));
        imp.pages.set_visible_child_name("transcribing");
        self.publish("transcribing", 0, 0.0);

        let win = self.clone();
        glib::spawn_future_local(async move {
            let result = win.finish(recording, abort).await;
            *win.imp().abort.borrow_mut() = None;
            win.set_busy(false);
            win.publish("idle", 0, 0.0);
            win.imp().preview_actions.set_visible(false);
            win.imp().live.borrow_mut().clear();
            win.imp().drafts.borrow_mut().clear();
            win.publish_live();
            win.load_meetings();
            win.offer_recovery();
            match result {
                Ok(dir) => {
                    win.show_meeting(&dir);
                    win.notify_ready(&dir);
                    // Once the model is here, every meeting gets its summary.
                    let writer = summary::Writer::configured();
                    if summary::enabled() && writer.ready() {
                        win.summarize(&dir, writer);
                    }
                }
                Err(e) if e == CANCELLED => {
                    win.toast(&gettext("Transcript cancelled; the audio is kept"));
                    win.show_ready();
                }
                Err(e) => {
                    win.toast(&format!(
                        "{}: {e}",
                        gettext("Could not write the transcript")
                    ));
                    win.show_ready();
                }
            }
        });
    }

    /// Saves the audio of a stopped recording into its meeting folder and
    /// transcribes it there. Returns the folder.
    async fn finish(&self, recording: Recording, abort: Abort) -> Result<PathBuf, String> {
        let Recording {
            staging,
            note,
            speaking,
            ..
        } = recording;
        let out = session::meeting_dir(&session::meetings_root(), note.started_at, &note.title);
        // The preview's model has to leave the GPU before the final one comes.
        let preview = self.imp().preview.borrow_mut().take();
        let lines = gio::spawn_blocking(move || preview.map(Preview::finish).unwrap_or_default())
            .await
            .unwrap_or_default();
        if let Err(e) = session::private_dir(&session::meetings_root(), &out) {
            minutes_engine::warn(format!("could not make {}: {e}", out.display()));
        }
        self.save_preview(&out, &note, lines, &speaking);
        if let Err(e) = teams::save_speaking(&out, &speaking) {
            minutes_engine::warn(format!("could not keep who Teams showed speaking: {e}"));
        }
        let speakers = {
            let seen = self.imp().teams.borrow();
            [
                seen.me
                    .clone()
                    .unwrap_or_else(|| meeting::DEFAULT_YOU.to_owned()),
                seen.other().unwrap_or(meeting::DEFAULT_REMOTE).to_owned(),
            ]
        };

        let (events_tx, events_rx) = async_channel::unbounded::<Event>();
        let (done_tx, done_rx) = async_channel::bounded(1);
        *self.imp().progress_events.borrow_mut() = Some(events_tx.clone());
        let (dir, thread_abort) = (out.clone(), abort.clone());
        std::thread::spawn(move || {
            let result =
                session::write_up(&staging, &dir, &note, speakers, &events_tx, &thread_abort);
            let _ = done_tx.send_blocking(result);
            let _ = events_tx.send_blocking(Event::Finished);
        });
        let imp = self.imp();
        while let Ok(event) = events_rx.recv().await {
            match event {
                Event::Stage(stage) => imp.progress.set_text(Some(&stage_label(&stage))),
                Event::Progress(fraction) => {
                    imp.progress.set_fraction(fraction);
                    // Whole percents: enough for a label, and few D-Bus signals.
                    self.publish("transcribing", 0, (fraction * 100.0).floor() / 100.0);
                }
                Event::Segment(_) => {}
                Event::Finished => break,
            }
        }
        imp.progress_events.borrow_mut().take();
        // Cancelled while whisper was out of reach (loading the model, say):
        // the thread is left to finish or not on its own, the audio is kept.
        if abort.load(Ordering::Relaxed) && done_rx.is_empty() {
            minutes_engine::warn("transcript cancelled before whisper stopped; left running");
            return Err(CANCELLED.into());
        }
        let result = done_rx
            .recv()
            .await
            .unwrap_or_else(|_| Err("the transcription stopped unexpectedly".into()));
        if result.is_ok() {
            self.name_from_teams(&out, &speaking);
        }
        result.map(|()| out)
    }

    /// Gives the other side's voices in the finished transcript the names of
    /// the people Teams showed speaking during their lines.
    fn name_from_teams(&self, dir: &Path, speaking: &teams::Speaking) {
        if speaking.iter().all(|(_, names)| names.is_empty()) {
            return;
        }
        let Some((_, mut manifest)) = meeting::open(dir) else {
            return;
        };
        let transcript = dir.join("transcript.md");
        let Ok(markdown) = std::fs::read_to_string(&transcript) else {
            return;
        };
        let me = self.imp().teams.borrow().me.clone();
        let named = session::name_from_teams(&mut manifest, &markdown, speaking, me.as_deref());
        if named == markdown {
            return;
        }
        if let Err(e) = std::fs::write(&transcript, named)
            .and_then(|()| meeting::write(dir, &manifest).map(|_| ()))
        {
            minutes_engine::warn(format!("could not name the speakers from Teams: {e}"));
        }
    }

    fn cancel(&self) {
        let imp = self.imp();
        if let Some(abort) = imp.abort.borrow().as_ref() {
            abort.store(true, Ordering::Relaxed);
        }
        if let Some(events) = imp.progress_events.borrow().as_ref() {
            let _ = events.try_send(Event::Finished);
        }
    }

    /// The meeting folders, newest first.
    fn load_meetings(&self) {
        let imp = self.imp();
        imp.meetings.remove_all();
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(session::meetings_root())
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        dirs.reverse();
        let mut shown = 0;
        for dir in dirs {
            let Some((_, manifest)) = meeting::open(&dir) else {
                continue;
            };
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&manifest.title))
                .subtitle(date_of(manifest.started_at))
                .activatable(true)
                .build();
            unsafe { row.set_data("dir", dir) };
            imp.meetings.append(&row);
            shown += 1;
        }
        imp.sidebar_stack
            .set_visible_child_name(if shown == 0 { "empty" } else { "list" });
    }

    pub fn show_meeting(&self, dir: &Path) {
        let imp = self.imp();
        let Some((dir, manifest)) = meeting::open(dir) else {
            self.toast(&gettext("This meeting could not be read"));
            return;
        };
        let markdown = std::fs::read_to_string(dir.join("transcript.md")).unwrap_or_default();
        imp.transcript.remove_all();
        for line in markdown.lines() {
            if let Some((time, speaker, text)) = session::parse_segment(line) {
                imp.transcript.append(&transcript_row(time, speaker, text));
            }
        }
        if imp.transcript.first_child().is_none() {
            imp.transcript.append(&transcript_row(
                "",
                "",
                &gettext("Nobody was heard in this meeting."),
            ));
        }
        *imp.markdown.borrow_mut() = markdown;
        *imp.shown.borrow_mut() = Some(dir.clone());
        self.show_summary(&dir);
        self.update_review_banner();
        imp.content_page.set_title(&manifest.title);
        imp.copy_button.set_visible(true);
        imp.pages.set_visible_child_name("transcript");
        imp.split_view.set_show_content(true);
    }

    /// Offers to check the words Minutes was unsure of in the meeting shown.
    fn update_review_banner(&self) {
        let imp = self.imp();
        let count = imp
            .shown
            .borrow()
            .as_deref()
            .map_or(0, |dir| review::load(dir).len());
        if count > 0 {
            imp.review_banner.set_title(
                &ngettext("%d word to check", "%d words to check", count as u32)
                    .replace("%d", &count.to_string()),
            );
        }
        imp.review_banner.set_revealed(count > 0);
    }

    /// The words of the meeting shown to check: each with the line it is in,
    /// a way to hear it, and a spelling to keep or a word to set aside.
    fn review_words(&self) {
        let Some(dir) = self.imp().shown.borrow().clone() else {
            return;
        };
        let doubts = review::load(&dir);
        if doubts.is_empty() {
            return;
        }
        let page = adw::PreferencesPage::new();
        let intro = adw::PreferencesGroup::builder()
            .description(gettext(
                "Whisper was unsure of these words, or wrote them several ways. What you keep is corrected here and goes to your settings, so the next meetings get it right; what you set aside is not asked again.",
            ))
            .build();
        page.add(&intro);
        for doubt in doubts {
            page.add(&self.review_group(&dir, &page, doubt));
        }
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&page));
        let dialog = adw::Dialog::builder()
            .title(gettext("Words to Check"))
            .content_width(560)
            .content_height(640)
            .child(&toolbar)
            .build();
        let weak = self.downgrade();
        dialog.connect_closed(move |_| {
            if let Some(win) = weak.upgrade()
                && let Some(player) = win.imp().player.borrow_mut().take()
            {
                player.pause();
            }
        });
        dialog.present(Some(self));
    }

    fn review_group(
        &self,
        dir: &Path,
        page: &adw::PreferencesPage,
        doubt: review::Doubt,
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title(glib::markup_escape_text(&doubt.spellings.join(", ")).as_str())
            .description(
                glib::markup_escape_text(&format!(
                    "{} · « {} »",
                    clock((doubt.at_ms / 1000).max(0) as u64),
                    doubt.line
                ))
                .as_str(),
            )
            .build();
        let entry = adw::EntryRow::builder()
            .title(gettext("Spelling"))
            .text(doubt.spellings[0].as_str())
            .build();
        let button = |icon: &str, tip: String| {
            gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tip)
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build()
        };
        let listen = button("media-playback-start-symbolic", gettext("Listen"));
        let keep = button("object-select-symbolic", gettext("Keep This Spelling"));
        let aside = button("edit-delete-symbolic", gettext("Set Aside"));
        entry.add_suffix(&listen);
        entry.add_suffix(&keep);
        entry.add_suffix(&aside);
        group.add(&entry);

        let weak = self.downgrade();
        let (at_ms, folder) = (doubt.at_ms, dir.to_path_buf());
        listen.connect_clicked(move |_| {
            if let Some(win) = weak.upgrade() {
                win.play_at(&folder, at_ms);
            }
        });
        let weak = self.downgrade();
        let (folder, spellings) = (dir.to_path_buf(), doubt.spellings.clone());
        let (page_ref, group_ref, entry_ref) = (page.clone(), group.clone(), entry.clone());
        keep.connect_clicked(move |_| {
            let word = entry_ref.text().trim().to_owned();
            if word.is_empty() {
                return;
            }
            if let Some(win) = weak.upgrade() {
                win.keep_word(&folder, &spellings, &word);
                page_ref.remove(&group_ref);
            }
        });
        let weak = self.downgrade();
        let (folder, spellings) = (dir.to_path_buf(), doubt.spellings);
        let (page_ref, group_ref) = (page.clone(), group.clone());
        aside.connect_clicked(move |_| {
            if let Some(win) = weak.upgrade() {
                win.set_aside(&folder, &spellings);
                page_ref.remove(&group_ref);
            }
        });
        group
    }

    /// Plays the meeting from a second before `at_ms`, for five seconds.
    fn play_at(&self, dir: &Path, at_ms: i64) {
        let audio = [dir.join("audio.ogg"), dir.join(".tracks/computer.ogg")]
            .into_iter()
            .find(|path| path.exists());
        let Some(audio) = audio else {
            self.toast(&gettext("This meeting has no audio to play"));
            return;
        };
        if let Some(old) = self.imp().player.borrow_mut().take() {
            old.pause();
        }
        let player = gtk::MediaFile::for_filename(&audio);
        let from = (at_ms - 1000).max(0) * 1000;
        // Seeking works once the file is ready.
        player.connect_prepared_notify(move |player| {
            if player.is_prepared() {
                player.seek(from);
                player.play();
            }
        });
        let weak = player.downgrade();
        glib::timeout_add_local_once(Duration::from_secs(6), move || {
            if let Some(player) = weak.upgrade() {
                player.pause();
            }
        });
        *self.imp().player.borrow_mut() = Some(player);
    }

    /// Keeps `word` as the spelling of what was written `spellings`: in this
    /// transcript now, and for whisper and the fixes of the meetings to come.
    fn keep_word(&self, dir: &Path, spellings: &[String], word: &str) {
        let transcript = dir.join("transcript.md");
        let mut markdown = std::fs::read_to_string(&transcript).unwrap_or_default();
        for spelling in spellings {
            markdown = minutes_engine::glossary::fix_markdown(&markdown, spelling, word);
        }
        let written = std::fs::write(&transcript, &markdown)
            .and_then(|()| minutes_engine::models::learn(word))
            .and_then(|()| {
                spellings
                    .iter()
                    .try_for_each(|spelling| minutes_engine::models::add_fix(spelling, word))
            })
            .and_then(|()| review::settle(dir, &spellings[0]));
        if let Err(e) = written {
            self.toast(&format!("{}: {e}", gettext("Could not keep the word")));
        }
        self.show_meeting(dir);
    }

    /// Sets the word written `spellings` aside: it is not asked about again.
    fn set_aside(&self, dir: &Path, spellings: &[String]) {
        let written = spellings
            .iter()
            .try_for_each(|spelling| minutes_engine::models::ignore(spelling))
            .and_then(|()| review::settle(dir, &spellings[0]));
        if let Err(e) = written {
            self.toast(&format!("{}: {e}", gettext("Could not set the word aside")));
        }
        self.update_review_banner();
    }

    /// The name of a line of the preview said from `start_ms` to `end_ms`:
    /// on the other side, the person Teams showed speaking meanwhile, when
    /// there was one; else as `side_name`.
    fn line_name(&self, label: &str, start_ms: i64, end_ms: i64) -> String {
        let recording = self.imp().recording.borrow();
        let speaking = recording.as_ref().map_or(&[][..], |r| &r.speaking[..]);
        self.name_in(label, start_ms, end_ms, speaking)
    }

    /// `line_name` from a given record of who spoke.
    fn name_in(
        &self,
        label: &str,
        start_ms: i64,
        end_ms: i64,
        speaking: &teams::Speaking,
    ) -> String {
        if label == meeting::DEFAULT_REMOTE {
            let me = self.imp().teams.borrow().me.clone();
            let heard = teams::speaker_between(speaking, start_ms, end_ms);
            if let Some(name) = heard.filter(|n| Some(n) != me.as_ref()) {
                return name;
            }
        }
        self.side_name(label)
    }

    /// Keeps the names seen in Teams with the recording, so whisper expects
    /// them, now for the preview and later for the transcript, also after a
    /// crash.
    fn note_names(&self) {
        let names: Vec<String> = {
            let seen = self.imp().teams.borrow();
            seen.me.iter().chain(&seen.others).cloned().collect()
        };
        minutes_engine::glossary::set_names(&names);
        if let Some(recording) = self.imp().recording.borrow_mut().as_mut() {
            recording.note.names = names;
            if let Err(e) = recording.note.write(&recording.staging) {
                minutes_engine::warn(format!("could not keep the names seen in Teams: {e}"));
            }
        }
    }

    /// Where the recording is now, in milliseconds of audio.
    fn heard_ms(&self) -> i64 {
        self.imp()
            .recording
            .borrow()
            .as_ref()
            .map_or(0, |r| r.elapsed().as_millis() as i64)
    }

    /// A side's label as the preview shows it: the names Teams gave, when it did.
    fn side_name(&self, label: &str) -> String {
        let seen = self.imp().teams.borrow();
        match label {
            meeting::DEFAULT_YOU => seen.me.clone().unwrap_or_else(|| gettext("You")),
            meeting::DEFAULT_REMOTE => seen
                .other()
                .map_or_else(|| gettext("Others"), str::to_owned),
            other => other.to_owned(),
        }
    }

    fn toggle_mute(&self) {
        let imp = self.imp();
        imp.muted_here.set(!imp.muted_here.get());
        self.apply_mute();
    }

    /// Silence on your track while you mute it here or in Teams.
    fn apply_mute(&self) {
        let imp = self.imp();
        let muted = imp.muted_here.get() || imp.teams.borrow().muted;
        if let Some((mic, _)) = imp.sources.borrow().as_ref() {
            mic.set_muted(muted);
        }
        imp.mute_button.set_label(&if imp.muted_here.get() {
            gettext("_Unmute My Microphone")
        } else {
            gettext("_Mute My Microphone")
        });
        self.describe_recording();
        self.publish_mute(imp.muted_here.get());
    }

    /// `app.mute`: whether you muted your microphone here, for the Shell extension.
    fn publish_mute(&self, muted: bool) {
        if let Some(action) = self
            .application()
            .and_then(|app| app.lookup_action("mute"))
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_state(&muted.to_variant());
        }
    }

    /// While recording, reads Teams twice a second when `teams_debug_port`
    /// is set: whether you are muted there, and who is in the call.
    fn watch_teams(&self) {
        let Some(port) = minutes_engine::models::config_value("teams_debug_port")
            .and_then(|p| p.parse::<u16>().ok())
        else {
            return;
        };
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            // Reads in a row showing Teams out of the call, after it was in one.
            let (mut was_in_call, mut out) = (false, 0);
            loop {
                let snapshot = gio::spawn_blocking(move || teams::snapshot(port))
                    .await
                    .ok()
                    .flatten();
                let Some(win) = weak.upgrade() else {
                    return;
                };
                if win.imp().recording.borrow().is_none() {
                    return;
                }
                // Teams no longer in the call it was in, three reads in a row
                // (a page redrawn for a moment is not a call left): stop.
                // Unreachable Teams proves nothing and changes nothing.
                match &snapshot {
                    Some(s) if s.in_call => (was_in_call, out) = (true, 0),
                    Some(_) if was_in_call => out += 1,
                    _ => {}
                }
                if let Some(s) = &snapshot {
                    win.imp().teams.borrow_mut().in_call = s.in_call;
                }
                if out >= 3 {
                    win.call_over("Teams", "Teams showed no call three reads in a row");
                    return;
                }
                if let Some(snapshot) = snapshot.filter(|s| s.in_call) {
                    if let Some(recording) = win.imp().recording.borrow_mut().as_mut()
                        && recording.since.is_some()
                    {
                        let at = recording.elapsed().as_millis() as i64;
                        recording.speaking.push((at, snapshot.speaking.clone()));
                    }
                    let changed = {
                        let mut seen = win.imp().teams.borrow_mut();
                        let before = (seen.muted, seen.me.clone(), seen.others.len());
                        seen.muted = snapshot.muted;
                        if let Some(me) = snapshot.me() {
                            seen.me = Some(me.to_owned());
                        }
                        seen.others.extend(snapshot.others());
                        // Once your name is known, it is no other.
                        if let Some(me) = seen.me.clone() {
                            seen.others.remove(&me);
                        }
                        before != (seen.muted, seen.me.clone(), seen.others.len())
                    };
                    if changed {
                        win.apply_mute();
                        win.publish_live();
                        win.note_names();
                    }
                }
                drop(win);
                glib::timeout_future(Duration::from_millis(500)).await;
            }
        });
    }

    /// Starts the preview of a recording and shows its lines as they come.
    fn start_preview(&self, staging: &Path, language: &str) {
        let imp = self.imp();
        imp.live.borrow_mut().clear();
        imp.drafts.borrow_mut().clear();
        imp.live_list.remove_all();
        imp.live_group.set_visible(false);
        imp.live_group.set_description(Some(&gettext(
            "Written as the call goes on; the transcript made at the end is better",
        )));
        *imp.preview_file.borrow_mut() = None;
        let (tx, rx) = async_channel::unbounded::<Update>();
        *imp.preview.borrow_mut() = Some(Preview::start(staging, language, tx));
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(update) = rx.recv().await {
                let Some(win) = weak.upgrade() else {
                    return;
                };
                match update {
                    Update::Lines(lines) => win.add_live(lines),
                    Update::Draft {
                        speaker,
                        start_ms,
                        text,
                        ..
                    } => win.set_draft(speaker, start_ms, text),
                    Update::Slow { device } => win.show_slow(device),
                }
            }
        });
    }

    fn add_live(&self, lines: Vec<Segment>) {
        let imp = self.imp();
        imp.live_group.set_visible(true);
        // The drafts stay below the lines that are done.
        for (_, _, _, row) in imp.drafts.borrow().iter() {
            imp.live_list.remove(row);
        }
        for line in &lines {
            let time = clock((line.start_ms / 1000).max(0) as u64);
            imp.live_list.append(&transcript_row(
                &time,
                &self.line_name(&line.speaker, line.start_ms, line.end_ms),
                &line.text,
            ));
        }
        for (_, _, _, row) in imp.drafts.borrow().iter() {
            imp.live_list.append(row);
        }
        imp.live.borrow_mut().extend(lines);
        self.live_changed();
    }

    /// Says the preview cannot keep up, and what whisper runs on: most often
    /// the integrated GPU or the processor because the usual GPU is missing.
    fn show_slow(&self, device: Option<String>) {
        let imp = self.imp();
        let text = match device {
            Some(device) => gettext(
                "Behind the call: whisper runs on {device}, slower than people speak. \
                 After a graphics driver update, restart the computer to get the usual GPU back.",
            )
            .replace("{device}", &device),
            None => gettext(
                "Behind the call: whisper runs on the processor, slower than people speak. \
                 After a graphics driver update, restart the computer to get the GPU back.",
            ),
        };
        imp.live_group.set_description(Some(&text));
        imp.live_group.set_visible(true);
    }

    /// Shows what is being said on one side, greyed, until it is done; empty
    /// text takes it away.
    fn set_draft(&self, speaker: &'static str, start_ms: i64, text: String) {
        let imp = self.imp();
        let mut drafts = imp.drafts.borrow_mut();
        if let Some(i) = drafts.iter().position(|d| d.0 == speaker) {
            imp.live_list.remove(&drafts.remove(i).3);
        }
        if !text.is_empty() {
            imp.live_group.set_visible(true);
            let time = clock((start_ms / 1000).max(0) as u64);
            let name = self.line_name(speaker, start_ms, self.heard_ms());
            let row = transcript_row(&time, &name, &format!("{text} …"));
            row.add_css_class("dimmed");
            imp.live_list.append(&row);
            drafts.push((speaker, start_ms, text, row));
        }
        drop(drafts);
        self.live_changed();
    }

    fn live_changed(&self) {
        self.publish_live();
        // Follow the newest line once it is laid out.
        let adjustment = self.imp().live_scroller.vadjustment();
        glib::idle_add_local_once(move || adjustment.set_value(adjustment.upper()));
    }

    /// The last lines of the preview, for the Shell extension: `app.live`
    /// holds (time, speaker, text) for each.
    fn publish_live(&self) {
        let Some(action) = self
            .application()
            .and_then(|app| app.lookup_action("live"))
            .and_downcast::<gio::SimpleAction>()
        else {
            return;
        };
        let live = self.imp().live.borrow();
        let mut lines: Vec<(String, String, String)> = live
            .iter()
            .skip(live.len().saturating_sub(40))
            .map(|l| {
                (
                    clock((l.start_ms / 1000).max(0) as u64),
                    self.line_name(&l.speaker, l.start_ms, l.end_ms),
                    l.text.clone(),
                )
            })
            .collect();
        for (speaker, start_ms, text, _) in self.imp().drafts.borrow().iter() {
            lines.push((
                clock((start_ms / 1000).max(0) as u64),
                self.line_name(speaker, *start_ms, self.heard_ms()),
                format!("{text} …"),
            ));
        }
        action.set_state(&lines.to_variant());
    }

    /// Writes the preview into the meeting folder, to use while the final
    /// transcript is made.
    fn save_preview(
        &self,
        out: &Path,
        note: &Note,
        lines: Vec<Segment>,
        speaking: &teams::Speaking,
    ) {
        let imp = self.imp();
        if lines.is_empty() {
            return;
        }
        let date = glib::DateTime::from_unix_local(note.started_at)
            .and_then(|t| t.format("%Y-%m-%d %H:%M"))
            .map(|s| s.to_string())
            .unwrap_or_default();
        // With the names Teams gave, as the preview showed them.
        let lines = lines
            .into_iter()
            .map(|l| Segment {
                speaker: self.name_in(&l.speaker, l.start_ms, l.end_ms, speaking),
                ..l
            })
            .collect();
        let preview = Transcript {
            segments: lines,
            heard: Vec::new(),
            language: note.language.clone(),
            duration_secs: 0,
        };
        let title = format!("{} ({})", note.title, gettext("preview"));
        let path = out.join(PREVIEW_FILE);
        if std::fs::write(&path, transcribe::to_markdown(&title, &date, &preview)).is_ok() {
            *imp.preview_file.borrow_mut() = Some(path);
            imp.preview_actions.set_visible(true);
        }
    }

    fn copy_preview(&self) {
        let Some(path) = self.imp().preview_file.borrow().clone() else {
            return;
        };
        if let Ok(text) = std::fs::read_to_string(path) {
            self.clipboard().set_text(&text);
            self.toast(&gettext("Preview copied"));
        }
    }

    fn open_preview(&self) {
        let Some(path) = self.imp().preview_file.borrow().clone() else {
            return;
        };
        gtk::FileLauncher::new(Some(&gio::File::for_path(path))).launch(
            Some(self),
            gio::Cancellable::NONE,
            |_| {},
        );
    }

    /// A notification when the transcript is ready; clicking it opens the meeting.
    fn notify_ready(&self, dir: &Path) {
        let Some(app) = self.application() else {
            return;
        };
        if self.is_active() {
            return;
        }
        let title = meeting::open(dir).map(|(_, m)| m.title).unwrap_or_default();
        let notification = gio::Notification::new(&gettext("Transcript ready"));
        notification.set_body(Some(&title));
        notification.set_default_action_and_target_value(
            "app.open-meeting",
            Some(&dir.to_string_lossy().to_variant()),
        );
        app.send_notification(Some("transcript-ready"), &notification);
    }

    fn copy(&self) {
        let imp = self.imp();
        let summary = imp
            .shown
            .borrow()
            .as_deref()
            .and_then(|dir| std::fs::read_to_string(dir.join(summary::SUMMARY)).ok());
        match summary {
            Some(text) if imp.meeting_views.visible_child_name().as_deref() == Some("summary") => {
                self.clipboard().set_text(&text);
                self.toast(&gettext("Summary copied"));
            }
            _ => {
                self.clipboard().set_text(&imp.markdown.borrow());
                self.toast(&gettext("Transcript copied"));
            }
        }
    }

    /// The summary tab of the meeting in `dir`: the summary, the one being
    /// written, or a button to write it.
    fn show_summary(&self, dir: &Path) {
        let imp = self.imp();
        let enabled = summary::enabled();
        imp.meeting_switcher.set_visible(enabled);
        if !enabled {
            imp.meeting_views.set_visible_child_name("transcript");
            return;
        }
        let writing = imp
            .summarizing
            .borrow()
            .as_ref()
            .is_some_and(|(d, _)| d == dir);
        let text = std::fs::read_to_string(dir.join(summary::SUMMARY)).ok();
        let notes = session::notes(dir);
        if writing {
            imp.summary_stack.set_visible_child_name("writing");
        } else if let Some(text) = &text {
            fill_summary(&imp.summary_box, text, notes.as_deref());
            imp.summary_box
                .append(&summary_footer(summary::written_by(dir)));
            imp.summary_stack.set_visible_child_name("done");
        } else {
            let writer = summary::Writer::configured();
            imp.summary_offer.set_description(Some(&match writer {
                summary::Writer::Local if summary::ready() => gettext("Decisions, action items and open questions, written from the transcript and your notes on this computer."),
                summary::Writer::Local => gettext("Decisions, action items and open questions, written from the transcript and your notes on this computer. The first time, Minutes downloads the model that writes it: %d MB.")
                    .replace("%d", &summary::DOWNLOAD_MB.to_string()),
                summary::Writer::Claude => gettext("Decisions, action items and open questions, written by Claude from the transcript and your notes, which are sent to Anthropic."),
                summary::Writer::Codex => gettext("Decisions, action items and open questions, written by Codex from the transcript and your notes, which are sent to OpenAI."),
            }));
            imp.summary_stack.set_visible_child_name("offer");
        }
        imp.meeting_views
            .set_visible_child_name(if writing || text.is_some() {
                "summary"
            } else {
                "transcript"
            });
    }

    fn summarize_shown(&self) {
        if let Some(dir) = self.imp().shown.borrow().clone() {
            self.summarize(&dir, summary::Writer::configured());
        }
    }

    /// Writes the summary of the meeting in `dir` with `writer`, one meeting
    /// at a time.
    fn summarize(&self, dir: &Path, writer: summary::Writer) {
        let imp = self.imp();
        if imp.summarizing.borrow().is_some() || imp.recording.borrow().is_some() {
            return;
        }
        let abort = Abort::default();
        *imp.summarizing.borrow_mut() = Some((dir.to_path_buf(), abort.clone()));
        imp.summary_progress.set_fraction(0.0);
        imp.summary_progress.set_text(None);
        if imp.shown.borrow().as_deref() == Some(dir) {
            self.show_summary(dir);
        }
        let (events_tx, events_rx) = async_channel::unbounded::<Event>();
        let (done_tx, done_rx) = async_channel::bounded(1);
        let thread_dir = dir.to_path_buf();
        std::thread::spawn(move || {
            let result = summary::summarize(&thread_dir, writer, &events_tx, &abort);
            let _ = done_tx.send_blocking(result);
            let _ = events_tx.send_blocking(Event::Finished);
        });
        let (win, dir) = (self.clone(), dir.to_path_buf());
        glib::spawn_future_local(async move {
            while let Ok(event) = events_rx.recv().await {
                let imp = win.imp();
                match event {
                    Event::Stage(stage) => {
                        imp.summary_progress.set_text(Some(&stage_label(&stage)))
                    }
                    Event::Progress(fraction) => imp.summary_progress.set_fraction(fraction),
                    Event::Segment(_) => {}
                    Event::Finished => break,
                }
            }
            let result = done_rx
                .recv()
                .await
                .unwrap_or_else(|_| Err("the summary stopped unexpectedly".into()));
            win.imp().summarizing.borrow_mut().take();
            if win.imp().shown.borrow().as_deref() == Some(dir.as_path()) {
                win.show_summary(&dir);
            }
            if let Err(e) = result
                && e != CANCELLED
            {
                win.toast(&format!("{}: {e}", gettext("Could not write the summary")));
            }
        });
    }

    /// The settings: whether a summary is written after each meeting, and by
    /// whom, among those installed here.
    fn show_preferences(&self) {
        let writers: Vec<summary::Writer> = summary::Writer::ALL
            .into_iter()
            .filter(|w| w.available())
            .collect();
        let group = adw::PreferencesGroup::builder()
            .title(gettext("Summary"))
            .description(gettext(
                "On this computer, nothing leaves it. Claude and Codex write better summaries, quicker, through your own account: the transcript and your notes are then sent to Anthropic or OpenAI.",
            ))
            .build();
        let enabled = adw::SwitchRow::builder()
            .title(gettext("Write a Summary After Each Meeting"))
            .active(summary::enabled())
            .build();
        let names: Vec<String> = writers.iter().map(|w| writer_name(*w)).collect();
        let by = adw::ComboRow::builder()
            .title(gettext("Written By"))
            .model(&gtk::StringList::new(
                &names.iter().map(String::as_str).collect::<Vec<_>>(),
            ))
            .selected(
                writers
                    .iter()
                    .position(|w| *w == summary::Writer::configured())
                    .unwrap_or(0) as u32,
            )
            .build();
        enabled
            .bind_property("active", &by, "sensitive")
            .sync_create()
            .build();
        let weak = self.downgrade();
        enabled.connect_active_notify(move |row| {
            if let Err(e) = summary::set_enabled(row.is_active()) {
                minutes_engine::warn(format!("could not save the setting: {e}"));
            }
            if let Some(win) = weak.upgrade()
                && let Some(dir) = win.imp().shown.borrow().clone()
            {
                win.show_summary(&dir);
            }
        });
        let weak = self.downgrade();
        by.connect_selected_notify(move |row| {
            if let Some(writer) = writers.get(row.selected() as usize)
                && let Err(e) = writer.choose()
            {
                minutes_engine::warn(format!("could not save the setting: {e}"));
            }
            if let Some(win) = weak.upgrade()
                && let Some(dir) = win.imp().shown.borrow().clone()
            {
                win.show_summary(&dir);
            }
        });
        group.add(&enabled);
        group.add(&by);
        let page = adw::PreferencesPage::new();
        // Only where install.sh built CrispASR, with the GPU builds.
        if minutes_engine::cohere::installed() {
            let transcription = adw::PreferencesGroup::builder()
                .title(gettext("Transcription"))
                .build();
            let cohere = adw::SwitchRow::builder()
                .title(gettext("Transcribe With Cohere Transcribe 2"))
                .subtitle(gettext(
                    "Three to four times faster than Whisper, on this computer too. Its model (504 MB) is downloaded with the next transcript.",
                ))
                .active(minutes_engine::cohere::enabled())
                .build();
            cohere.connect_active_notify(|row| {
                if let Err(e) = minutes_engine::cohere::set_enabled(row.is_active()) {
                    minutes_engine::warn(format!("could not save the setting: {e}"));
                }
            });
            transcription.add(&cohere);
            page.add(&transcription);
        }
        page.add(&group);
        let dialog = adw::PreferencesDialog::new();
        dialog.add(&page);
        dialog.present(Some(self));
    }

    fn open_meeting_folder(&self) {
        if let Some(dir) = self.imp().shown.borrow().clone() {
            gtk::FileLauncher::new(Some(&gio::File::for_path(dir))).launch(
                Some(self),
                gio::Cancellable::NONE,
                |_| {},
            );
        }
    }

    /// Asks for the new name of the meeting shown.
    fn ask_rename_meeting(&self) {
        let Some(dir) = self.imp().shown.borrow().clone() else {
            return;
        };
        let title = meeting::open(&dir).map_or_else(String::new, |(_, m)| m.title);
        let entry = gtk::Entry::builder()
            .text(&title)
            .activates_default(true)
            .build();
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Rename Meeting"))
            .extra_child(&entry)
            .default_response("rename")
            .close_response("cancel")
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("rename", &gettext("_Rename")),
        ]);
        dialog.set_response_appearance("rename", adw::ResponseAppearance::Suggested);
        // Nothing to rename to: an empty name, or the same one.
        let update = {
            let dialog = dialog.clone();
            move |entry: &gtk::Entry| {
                let text = entry.text();
                let name = text.trim();
                dialog.set_response_enabled("rename", !name.is_empty() && name != title);
            }
        };
        update(&entry);
        entry.connect_changed(update);
        let weak = self.downgrade();
        dialog.connect_response(None, move |dialog, response| {
            let Some(win) = weak.upgrade() else {
                return;
            };
            if response != "rename" {
                return;
            }
            let Some(entry) = dialog.extra_child().and_downcast::<gtk::Entry>() else {
                return;
            };
            win.rename_meeting(&dir, &entry.text());
        });
        dialog.present(Some(self));
        entry.grab_focus();
    }

    fn rename_meeting(&self, dir: &Path, title: &str) {
        let imp = self.imp();
        // Its folder moves: a summary being written there would be lost.
        if imp
            .summarizing
            .borrow()
            .as_ref()
            .is_some_and(|(d, _)| d == dir)
        {
            self.toast(&gettext(
                "Wait for the summary to be written before renaming",
            ));
            return;
        }
        if let Some(player) = imp.player.borrow_mut().take() {
            player.pause();
        }
        match session::rename(dir, title) {
            Ok(moved) => {
                self.load_meetings();
                self.show_meeting(&moved);
            }
            Err(e) => self.toast(&format!("{}: {e}", gettext("Could not rename the meeting"))),
        }
    }

    /// Asks before the meeting shown goes to the trash, with its recording,
    /// transcript, summary and notes.
    fn ask_delete_meeting(&self) {
        let Some(dir) = self.imp().shown.borrow().clone() else {
            return;
        };
        let title = meeting::open(&dir).map_or_else(String::new, |(_, m)| m.title);
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Delete This Meeting?"))
            .body(
                gettext("“%s” goes to the trash with its recording, transcript, summary and notes. It can be restored from there.")
                    .replace("%s", &title),
            )
            .default_response("cancel")
            .close_response("cancel")
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("delete", &gettext("_Delete")),
        ]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        let weak = self.downgrade();
        dialog.connect_response(None, move |_, response| {
            if response == "delete"
                && let Some(win) = weak.upgrade()
            {
                win.delete_meeting(&dir);
            }
        });
        dialog.present(Some(self));
    }

    fn delete_meeting(&self, dir: &Path) {
        let imp = self.imp();
        if imp
            .summarizing
            .borrow()
            .as_ref()
            .is_some_and(|(d, _)| d == dir)
        {
            self.cancel_summary();
        }
        if let Some(player) = imp.player.borrow_mut().take() {
            player.pause();
        }
        // The trash, not a deletion: a meeting deleted by mistake comes back.
        match gio::File::for_path(dir).trash(gio::Cancellable::NONE) {
            Ok(()) => {
                self.load_meetings();
                self.show_ready();
                self.toast(&gettext("Meeting moved to the trash"));
            }
            Err(e) => self.toast(&format!(
                "{}: {e}",
                gettext("Could not move the meeting to the trash")
            )),
        }
    }

    fn cancel_summary(&self) {
        if let Some((_, abort)) = self.imp().summarizing.borrow().as_ref() {
            abort.store(true, Ordering::Relaxed);
        }
    }

    fn open_folder(&self) {
        let root = session::meetings_root();
        let _ = session::private_dir(&root, &root);
        gtk::FileLauncher::new(Some(&gio::File::for_path(root))).launch(
            Some(self),
            gio::Cancellable::NONE,
            |_| {},
        );
    }
}

/// Shows the summary's Markdown in `into`: a group for each `## section`, its
/// paragraphs and bullets in a card, then the notes typed during the call.
fn fill_summary(into: &gtk::Box, markdown: &str, notes: Option<&str>) {
    while let Some(child) = into.first_child() {
        into.remove(&child);
    }
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for line in markdown.lines() {
        let trimmed = line.trim();
        if let Some(title) = trimmed.strip_prefix("## ") {
            sections.push((title.trim().to_owned(), Vec::new()));
        } else if trimmed.is_empty() || trimmed.starts_with("# ") {
            continue;
        } else {
            if sections.is_empty() {
                sections.push((String::new(), Vec::new()));
            }
            sections
                .last_mut()
                .expect("a section")
                .1
                .push(line.to_owned());
        }
    }
    if let Some(notes) = notes {
        sections.push((
            gettext("Your Notes"),
            notes.lines().map(str::to_owned).collect(),
        ));
    }
    for (title, lines) in sections {
        let group = adw::PreferencesGroup::builder()
            .title(glib::markup_escape_text(&title))
            .build();
        let rows = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(12)
            .margin_bottom(12)
            .build();
        for line in &lines {
            rows.append(&summary_line(line));
        }
        let card = gtk::Box::builder().css_classes(["card"]).build();
        card.append(&rows);
        group.add(&card);
        into.append(&group);
    }
}

/// The name of `writer` in the settings and under a summary.
fn writer_name(writer: summary::Writer) -> String {
    match writer {
        summary::Writer::Local => gettext("This Computer"),
        summary::Writer::Claude => gettext("Claude (claude -p)"),
        summary::Writer::Codex => gettext("Codex (codex exec)"),
    }
}

/// Under a summary: who wrote it, and a menu to write it again with any
/// writer installed here.
fn summary_footer(by: Option<summary::Writer>) -> gtk::Widget {
    let label = gtk::Label::builder()
        .label(match by {
            Some(summary::Writer::Claude) => {
                gettext("Written by Claude, from the transcript sent to Anthropic")
            }
            Some(summary::Writer::Codex) => {
                gettext("Written by Codex, from the transcript sent to OpenAI")
            }
            _ => gettext("Written on this computer"),
        })
        .wrap(true)
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["dimmed", "caption"])
        .build();
    let menu = gio::Menu::new();
    for writer in summary::Writer::ALL.into_iter().filter(|w| w.available()) {
        menu.append(
            Some(&writer_name(writer)),
            Some(&format!("win.rewrite-summary::{}", writer.key())),
        );
    }
    let button = gtk::MenuButton::builder()
        .label(gettext("Write Again With"))
        .menu_model(&menu)
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build();
    let footer = gtk::Box::builder().spacing(12).build();
    footer.append(&label);
    footer.append(&button);
    footer.upcast()
}

/// A line of the summary: a paragraph, or a bullet whose text lines up after
/// its bullet when it wraps; an indented bullet goes a step further in.
fn summary_line(line: &str) -> gtk::Widget {
    let trimmed = line.trim();
    let indent = line.len() - line.trim_start().len();
    let item = trimmed
        .strip_prefix("* ")
        .or_else(|| trimmed.strip_prefix("- "));
    let text = gtk::Label::builder()
        .label(inline_markup(item.unwrap_or(trimmed).trim()))
        .use_markup(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .xalign(0.0)
        .hexpand(true)
        .selectable(true)
        .build();
    let row = gtk::Box::builder()
        .spacing(8)
        .margin_start(if item.is_some() && indent >= 2 {
            36
        } else {
            12
        })
        .margin_end(12)
        .build();
    if item.is_some() {
        let bullet = gtk::Label::builder()
            .label(if indent >= 2 { "◦" } else { "•" })
            .valign(gtk::Align::Start)
            .build();
        row.append(&bullet);
    }
    row.append(&text);
    row.upcast()
}

/// A line of Markdown as Pango markup: `**bold**` kept, the rest escaped.
fn inline_markup(line: &str) -> String {
    line.split("**")
        .enumerate()
        .map(|(i, part)| {
            let part = glib::markup_escape_text(part);
            if i % 2 == 1 {
                format!("<b>{part}</b>")
            } else {
                part.to_string()
            }
        })
        .collect()
}

/// One paragraph of the transcript: who and when above, what below.
fn transcript_row(time: &str, speaker: &str, text: &str) -> gtk::ListBoxRow {
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    if !speaker.is_empty() {
        let who = gtk::Label::builder()
            .label(format!("{speaker} · {time}"))
            .xalign(0.0)
            .css_classes(["caption-heading", "dimmed"])
            .build();
        body.append(&who);
    }
    let what = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        .build();
    body.append(&what);
    gtk::ListBoxRow::builder()
        .child(&body)
        .activatable(false)
        .build()
}

/// The preview written during the call, next to the final transcript.
pub const PREVIEW_FILE: &str = "transcript-preview.md";

/// `mm:ss`, or `h:mm:ss` from an hour on.
pub fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn date_of(started_at: i64) -> String {
    glib::DateTime::from_unix_local(started_at)
        .and_then(|t| t.format("%x %H:%M"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// The engine names its stages in English; show them in the user's language.
pub fn stage_label(stage: &str) -> String {
    // Downloads say how far they are: "Downloading model 42%".
    if let Some((label, percent)) = stage.rsplit_once(' ')
        && percent.ends_with('%')
        && percent[..percent.len() - 1].parse::<u32>().is_ok()
    {
        return format!("{} {percent}", stage_label(label));
    }
    match stage {
        "Writing the summary" => gettext("Writing the summary"),
        "Downloading llama.cpp" => gettext("Downloading llama.cpp"),
        "Downloading the summary model" => gettext("Downloading the summary model"),
        "Loading audio" => gettext("Loading the audio"),
        "Finding speakers" => gettext("Telling the voices apart"),
        "Loading model" => gettext("Loading the speech model"),
        "Transcribing" => gettext("Transcribing"),
        "Downloading model" => gettext("Downloading the speech model"),
        "Downloading the speaker model" => gettext("Downloading the speaker model"),
        other => other.to_owned(),
    }
}

fn language_name(code: &str) -> String {
    match code {
        "auto" => gettext("Detect Automatically"),
        "en" => gettext("English"),
        "fr" => gettext("French"),
        "nl" => gettext("Dutch"),
        "de" => gettext("German"),
        "es" => gettext("Spanish"),
        "it" => gettext("Italian"),
        "pt" => gettext("Portuguese"),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_shows_hours_only_when_there_are_some() {
        assert_eq!(clock(0), "00:00");
        assert_eq!(clock(65), "01:05");
        assert_eq!(clock(3_725), "1:02:05");
    }

    /// The whole window in one test: GTK runs on one thread, the first one
    /// that starts it. Skipped without a display; the CI gives it one.
    #[test]
    fn the_window_builds_and_shows_a_meeting() {
        if gtk::init().is_err() {
            // The CI gives it a display; there, not running is a failure.
            assert!(
                std::env::var_os("MINUTES_REQUIRE_DISPLAY").is_none(),
                "no display for the window test"
            );
            eprintln!("no display: window test skipped");
            return;
        }
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("io.github.gheop.Minutes.Test")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let win = MinutesWindow::new(&app);
        let imp = win.imp();

        assert_eq!(imp.pages.visible_child_name().as_deref(), Some("ready"));
        assert_eq!(
            imp.language_row.model().unwrap().n_items() as usize,
            LANGUAGES.len()
        );
        assert!(win.is_action_enabled("record"));
        assert!(!win.is_action_enabled("stop"));
        assert!(!win.is_action_enabled("pause"));

        // The preview shows its lines as they come, under the recording.
        assert!(!imp.live_group.property::<bool>("visible"));
        let line = |start_ms, speaker: &str, text: &str| Segment {
            start_ms,
            end_ms: start_ms + 2000,
            speaker: speaker.into(),
            text: text.into(),
        };
        win.add_live(vec![
            line(1000, "You", "Bonjour."),
            line(4000, "Remote", "Salut."),
        ]);
        assert!(imp.live_group.property::<bool>("visible"));
        assert_eq!(imp.live.borrow().len(), 2);
        assert!(imp.live_list.row_at_index(1).is_some() && imp.live_list.row_at_index(2).is_none());
        // A draft goes below, stays below new lines, and goes when emptied.
        win.set_draft("Remote", 6000, "Je voulais dire".into());
        win.add_live(vec![line(5000, "You", "Oui.")]);
        assert_eq!(
            imp.live_list.row_at_index(3),
            Some(imp.drafts.borrow()[0].3.clone())
        );
        win.set_draft("Remote", 6000, String::new());
        assert!(imp.drafts.borrow().is_empty() && imp.live_list.row_at_index(3).is_none());

        let dir = std::env::temp_dir().join(format!(
            "minutes-window-{}/202609261000 Budget",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("transcript.md"),
            "# Budget\n\n**[00:01] You:** Bonjour.\n\n**[00:04] Remote:** Salut.\n",
        )
        .unwrap();
        win.show_meeting(&dir);
        assert_eq!(
            imp.pages.visible_child_name().as_deref(),
            Some("transcript")
        );
        assert_eq!(imp.content_page.title(), "Budget");
        assert!(imp.copy_button.property::<bool>("visible"));
        let mut rows = 0;
        let mut child = imp.transcript.first_child();
        while let Some(row) = child {
            rows += 1;
            child = row.next_sibling();
        }
        assert_eq!(rows, 2);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn every_engine_language_has_a_name() {
        for (code, _) in LANGUAGES {
            assert_ne!(language_name(code), code, "no name for {code}");
        }
    }
}

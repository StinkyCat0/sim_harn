//! Native GTK3 window over the same files the CLI and daemon use.
//!
//! There is no browser and no HTTP hop: the four tabs call the harness crates
//! directly. GTK is reached through hand-written FFI because the workspace may
//! not add crates. Worker threads own the blocking work (a chat turn, a
//! provider probe, a directory scan) and hand results back to the GTK main
//! thread with `g_idle_add`; every widget mutation happens there.

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex};

use harness_daemon::{chat_once_with, ChatOptions, ChatOutcome};
use harness_loop::StepRecord;
use harness_schema::{RunManifest, SimRecord};

mod render;

// GTK/GLib enums and constants used by the calls below.
const GTK_WINDOW_TOPLEVEL: c_int = 0;
const GTK_ORIENTATION_HORIZONTAL: c_int = 0;
const GTK_ORIENTATION_VERTICAL: c_int = 1;
const GTK_WRAP_WORD_CHAR: c_int = 3;
const G_SOURCE_REMOVE: c_int = 0;
const GTK_STYLE_PROVIDER_PRIORITY_APPLICATION: c_uint = 600;

/// Opaque `GtkTextIter`: GTK3's struct is far smaller, but the FFI only needs
/// a suitably aligned scratch area that the library may fill in place.
#[repr(C, align(16))]
struct TextIter([u8; 512]);

#[link(name = "gtk-3")]
#[allow(dead_code)]
extern "C" {
    fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> c_int;
    fn gtk_main();
    fn gtk_main_quit();
    fn gtk_window_new(window_type: c_int) -> *mut c_void;
    fn gtk_window_set_title(window: *mut c_void, title: *const c_char);
    fn gtk_window_set_default_size(window: *mut c_void, width: c_int, height: c_int);
    fn gtk_container_add(container: *mut c_void, widget: *mut c_void);
    fn gtk_notebook_new() -> *mut c_void;
    fn gtk_notebook_append_page(
        notebook: *mut c_void,
        child: *mut c_void,
        tab_label: *mut c_void,
    ) -> c_int;
    fn gtk_box_new(orientation: c_int, spacing: c_int) -> *mut c_void;
    fn gtk_box_pack_start(
        box_: *mut c_void,
        child: *mut c_void,
        expand: c_int,
        fill: c_int,
        padding: c_uint,
    );
    fn gtk_button_new_with_label(label: *const c_char) -> *mut c_void;
    fn gtk_label_new(label: *const c_char) -> *mut c_void;
    fn gtk_label_set_text(label: *mut c_void, text: *const c_char);
    fn gtk_entry_new() -> *mut c_void;
    fn gtk_entry_get_text(entry: *mut c_void) -> *const c_char;
    fn gtk_entry_set_text(entry: *mut c_void, text: *const c_char);
    fn gtk_scrolled_window_new(horizontal: *mut c_void, vertical: *mut c_void) -> *mut c_void;
    fn gtk_text_view_new() -> *mut c_void;
    fn gtk_text_view_get_buffer(view: *mut c_void) -> *mut c_void;
    fn gtk_text_view_set_editable(view: *mut c_void, editable: c_int);
    fn gtk_text_view_set_cursor_visible(view: *mut c_void, visible: c_int);
    fn gtk_text_view_set_wrap_mode(view: *mut c_void, mode: c_int);
    fn gtk_text_view_set_monospace(view: *mut c_void, monospace: c_int);
    fn gtk_text_buffer_set_text(buffer: *mut c_void, text: *const c_char, len: c_int);
    fn gtk_text_buffer_get_end_iter(buffer: *mut c_void, iter: *mut c_void);
    fn gtk_text_buffer_insert_markup(
        buffer: *mut c_void,
        iter: *mut c_void,
        markup: *const c_char,
        len: c_int,
    );
    fn gtk_text_view_set_left_margin(view: *mut c_void, margin: c_int);
    fn gtk_text_view_set_right_margin(view: *mut c_void, margin: c_int);
    fn gtk_text_buffer_create_mark(
        buffer: *mut c_void,
        name: *const c_char,
        where_: *mut c_void,
        left_gravity: c_int,
    ) -> *mut c_void;
    fn gtk_text_buffer_move_mark(buffer: *mut c_void, mark: *mut c_void, where_: *mut c_void);
    fn gtk_text_view_scroll_to_mark(
        view: *mut c_void,
        mark: *mut c_void,
        within_margin: f64,
        use_align: c_int,
        xalign: f64,
        yalign: f64,
    );
    fn gtk_text_buffer_get_text(
        buffer: *mut c_void,
        start: *mut c_void,
        end: *mut c_void,
        include_hidden_chars: c_int,
    ) -> *mut c_char;
    fn gtk_widget_show_all(widget: *mut c_void);
    fn gtk_widget_set_sensitive(widget: *mut c_void, sensitive: c_int);
    fn gtk_widget_set_name(widget: *mut c_void, name: *const c_char);
    fn gtk_widget_set_no_show_all(widget: *mut c_void, no_show_all: c_int);
    fn gtk_widget_set_visible(widget: *mut c_void, visible: c_int);
    fn gtk_widget_set_margin_start(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_margin_end(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_margin_top(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_margin_bottom(widget: *mut c_void, margin: c_int);
    fn gtk_css_provider_new() -> *mut c_void;
    fn gtk_css_provider_load_from_data(
        provider: *mut c_void,
        data: *const c_char,
        length: isize,
        error: *mut *mut c_void,
    ) -> c_int;
    fn gtk_style_context_add_provider_for_screen(
        screen: *mut c_void,
        provider: *mut c_void,
        priority: c_uint,
    );
}

#[link(name = "gdk-3")]
#[allow(dead_code)]
extern "C" {
    fn gdk_screen_get_default() -> *mut c_void;
}

#[link(name = "gobject-2.0")]
#[allow(dead_code)]
extern "C" {
    fn g_signal_connect_data(
        instance: *mut c_void,
        signal: *const c_char,
        handler: *mut c_void,
        data: *mut c_void,
        destroy_data: *mut c_void,
        flags: c_int,
    ) -> c_ulong;
    fn g_object_unref(object: *mut c_void);
}

#[link(name = "glib-2.0")]
#[allow(dead_code)]
extern "C" {
    fn g_idle_add(
        function: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
        data: *mut c_void,
    ) -> c_uint;
    fn g_free(memory: *mut c_void);
}

/// The GTK-thread-only application state. It is leaked so signal and idle
/// callbacks always see a stable address; the process exits with the window.
struct App {
    root: PathBuf,
    window: *mut c_void,
    chat_history: *mut c_void,
    chat_end_mark: *mut c_void,
    chat_view: *mut c_void,
    chat_entry: *mut c_void,
    chat_send: *mut c_void,
    chat_stop: *mut c_void,
    chat_status: *mut c_void,
    approval_entry: *mut c_void,
    approval_row: *mut c_void,
    chat_cancel: Arc<AtomicBool>,
    chat_busy: bool,
    last_prompt: Option<String>,
    session: Option<String>,
    runs_buffer: *mut c_void,
    runs_text: String,
    session_entry: *mut c_void,
    sessions_buffer: *mut c_void,
    sessions_text: String,
    sim_entry: *mut c_void,
    sim_buffer: *mut c_void,
    sim_text: String,
    provider_buffer: *mut c_void,
    provider_text: String,
}

static APP: AtomicPtr<App> = AtomicPtr::new(std::ptr::null_mut());

enum Update {
    /// The worker stores the turn here; the GTK-thread idle callback takes it.
    Chat(Arc<Mutex<Option<Result<ChatDone, String>>>>),
    Progress(String),
    Runs(Result<String, String>),
    Sessions(Result<String, String>),
    Sim(Result<String, String>),
    Provider(Result<String, String>),
}

struct ChatDone {
    text: Option<String>,
    reason: String,
    status: String,
    session_id: String,
    run_id: String,
    turns: u32,
    tool_calls: u32,
    steps: usize,
    duration_ms: u64,
    tokens_in: u32,
    tokens_out: u32,
    estimated_cost_usd: f64,
    approvals_required: u32,
    pending_approvals: Vec<harness_loop::run_report::PendingApproval>,
}

impl App {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            window: std::ptr::null_mut(),
            chat_history: std::ptr::null_mut(),
            chat_end_mark: std::ptr::null_mut(),
            chat_view: std::ptr::null_mut(),
            chat_entry: std::ptr::null_mut(),
            chat_send: std::ptr::null_mut(),
            chat_stop: std::ptr::null_mut(),
            chat_status: std::ptr::null_mut(),
            approval_entry: std::ptr::null_mut(),
            approval_row: std::ptr::null_mut(),
            chat_cancel: Arc::new(AtomicBool::new(false)),
            chat_busy: false,
            last_prompt: None,
            session: None,
            runs_buffer: std::ptr::null_mut(),
            runs_text: String::new(),
            session_entry: std::ptr::null_mut(),
            sessions_buffer: std::ptr::null_mut(),
            sessions_text: String::new(),
            sim_entry: std::ptr::null_mut(),
            sim_buffer: std::ptr::null_mut(),
            sim_text: String::new(),
            provider_buffer: std::ptr::null_mut(),
            provider_text: String::new(),
        }
    }

    fn chat_append(&mut self, text: &str) {
        if self.chat_history.is_null() {
            return;
        }
        let markup = render::markdown_to_pango(text);
        let encoded = cstring(&markup);
        unsafe {
            let mut iter = TextIter([0u8; 512]);
            gtk_text_buffer_get_end_iter(self.chat_history, iter.0.as_mut_ptr().cast());
            gtk_text_buffer_insert_markup(
                self.chat_history,
                iter.0.as_mut_ptr().cast(),
                encoded.as_ptr(),
                -1,
            );
            if !self.chat_end_mark.is_null() {
                gtk_text_buffer_get_end_iter(self.chat_history, iter.0.as_mut_ptr().cast());
                gtk_text_buffer_move_mark(
                    self.chat_history,
                    self.chat_end_mark,
                    iter.0.as_mut_ptr().cast(),
                );
                if !self.chat_view.is_null() {
                    gtk_text_view_scroll_to_mark(
                        self.chat_view,
                        self.chat_end_mark,
                        0.0,
                        1,
                        0.0,
                        1.0,
                    );
                }
            }
        }
    }
}

fn project_root() -> PathBuf {
    std::env::var_os("SIM_HARN_ROOT")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn chat_intro(root: &Path) -> String {
    format!(
        "## sim_harn desktop\n\n\
         Project root: `{}`\n\n\
         Prompts run the full harness loop (context, tools, guard, sandbox) and\n\
         persist the transcript under `.sim_harn/sessions/`. Replies render Markdown.\n\n",
        root.display()
    )
}

fn cstring(value: &str) -> CString {
    CString::new(value.replace('\0', "")).unwrap_or_default()
}

unsafe fn set_buffer_text(buffer: *mut c_void, text: &str) {
    if buffer.is_null() {
        return;
    }
    let encoded = cstring(text);
    gtk_text_buffer_set_text(buffer, encoded.as_ptr(), -1);
}

unsafe fn set_entry_text(entry: *mut c_void, text: &str) {
    let encoded = cstring(text);
    gtk_entry_set_text(entry, encoded.as_ptr());
}

unsafe fn entry_text(entry: *mut c_void) -> String {
    let raw = gtk_entry_get_text(entry);
    if raw.is_null() {
        String::new()
    } else {
        CStr::from_ptr(raw).to_string_lossy().into_owned()
    }
}

unsafe fn connect(instance: *mut c_void, signal: &str, handler: *const (), data: *mut c_void) {
    let name = cstring(signal);
    g_signal_connect_data(
        instance,
        name.as_ptr(),
        handler as *mut c_void,
        data,
        std::ptr::null_mut(),
        0,
    );
}

unsafe fn text_view() -> (*mut c_void, *mut c_void) {
    let view = gtk_text_view_new();
    gtk_text_view_set_editable(view, 0);
    gtk_text_view_set_cursor_visible(view, 0);
    gtk_text_view_set_wrap_mode(view, GTK_WRAP_WORD_CHAR);
    gtk_text_view_set_monospace(view, 1);
    (view, gtk_text_view_get_buffer(view))
}

unsafe fn text_area(text: &str) -> (*mut c_void, *mut c_void) {
    let (view, buffer) = text_view();
    let scroll = gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut());
    gtk_container_add(scroll, view);
    set_buffer_text(buffer, text);
    (scroll, buffer)
}

/// The chat view renders Pango markup, so it is proportional and padded rather
/// than monospace. Returns `(scroll, view, buffer)`.
unsafe fn chat_text_area() -> (*mut c_void, *mut c_void, *mut c_void) {
    let view = gtk_text_view_new();
    gtk_text_view_set_editable(view, 0);
    gtk_text_view_set_cursor_visible(view, 0);
    gtk_text_view_set_wrap_mode(view, GTK_WRAP_WORD_CHAR);
    gtk_text_view_set_left_margin(view, 14);
    gtk_text_view_set_right_margin(view, 14);
    style_widget(view, "chat");
    let scroll = gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut());
    gtk_container_add(scroll, view);
    (scroll, view, gtk_text_view_get_buffer(view))
}

unsafe fn tab_label(text: &str) -> *mut c_void {
    gtk_label_new(cstring(text).as_ptr())
}

fn schedule(update: Update) {
    unsafe {
        let pointer = Box::into_raw(Box::new(update));
        g_idle_add(Some(idle_trampoline), pointer as *mut c_void);
    }
}

unsafe fn app_mut(data: *mut c_void) -> &'static mut App {
    if data.is_null() {
        &mut *APP.load(Ordering::SeqCst)
    } else {
        &mut *(data as *mut App)
    }
}

unsafe fn set_approval_visible(app: &App, visible: bool) {
    if app.approval_row.is_null() {
        return;
    }
    if visible {
        gtk_widget_set_no_show_all(app.approval_row, 0);
        gtk_widget_show_all(app.approval_row);
    } else {
        gtk_widget_set_no_show_all(app.approval_row, 1);
        gtk_widget_set_visible(app.approval_row, 0);
    }
}

unsafe fn set_chat_status(app: &App, text: &str) {
    if !app.chat_status.is_null() {
        gtk_label_set_text(app.chat_status, cstring(text).as_ptr());
    }
}

unsafe extern "C" fn on_destroy(_window: *mut c_void, _data: *mut c_void) {
    gtk_main_quit();
}

unsafe extern "C" fn on_chat_send(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    if app.chat_busy {
        return;
    }
    let prompt = entry_text(app.chat_entry).trim().to_string();
    if prompt.is_empty() {
        return;
    }
    app.chat_busy = true;
    app.last_prompt = Some(prompt.clone());
    set_approval_visible(app, false);
    app.chat_cancel.store(false, Ordering::SeqCst);
    gtk_widget_set_sensitive(app.chat_send, 0);
    gtk_widget_set_sensitive(app.chat_stop, 1);
    set_entry_text(app.chat_entry, "");
    set_chat_status(app, "thinking…");
    app.chat_append(&format!("**You:** {prompt}\n\n"));

    let root = app.root.clone();
    let session = app.session.clone();
    let cancel = Arc::clone(&app.chat_cancel);
    let result_slot: Arc<Mutex<Option<Result<ChatDone, String>>>> = Arc::new(Mutex::new(None));
    let worker_slot = Arc::clone(&result_slot);
    std::thread::spawn(move || {
        let progress = Arc::new(|step: &StepRecord| {
            let text = format!(
                "turn {} · {} {}",
                step.turn,
                step.kind,
                if step.label.is_empty() {
                    "working…"
                } else {
                    step.label.as_str()
                }
            );
            schedule(Update::Progress(text));
        });
        let options = ChatOptions {
            model: true,
            approved: Vec::new(),
            cancel: Some(cancel),
            on_step: Some(progress),
        };
        let result = chat_once_with(&root, &prompt, session.as_deref(), None, options)
            .map(chat_done)
            .map_err(|error| error.to_string());
        if let Ok(mut slot) = worker_slot.lock() {
            *slot = Some(result);
        }
        schedule(Update::Chat(worker_slot));
    });
}

unsafe extern "C" fn on_chat_stop(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    if !app.chat_busy {
        return;
    }
    app.chat_cancel.store(true, Ordering::SeqCst);
    set_chat_status(app, "stopping after the current tool call…");
}

unsafe extern "C" fn on_chat_approve(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    let Some(session) = app.session.clone() else {
        set_chat_status(app, "no session to approve");
        return;
    };
    if app.chat_busy {
        set_chat_status(app, "wait for the running turn before approving");
        return;
    }
    let prefix = entry_text(app.approval_entry).trim().to_string();
    if prefix.is_empty() {
        set_chat_status(app, "enter an approval prefix or tool name");
        return;
    }
    let root = app.root.clone();
    match harness_daemon::chat::approve_session(&root, &session, &prefix) {
        Ok(grants) => {
            set_chat_status(
                app,
                &format!(
                    "approved {prefix:?}; grants: {} · send the prompt again",
                    grants.len()
                ),
            );
            set_entry_text(app.approval_entry, "");
        }
        Err(error) => set_chat_status(app, &format!("approval failed: {error}")),
    }
}

unsafe extern "C" fn on_chat_new(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    if app.chat_busy {
        return;
    }
    app.session = None;
    set_approval_visible(app, false);
    set_buffer_text(app.chat_history, "");
    let intro = chat_intro(&app.root);
    app.chat_append(&intro);
    set_chat_status(app, "new session");
}

unsafe extern "C" fn on_runs_refresh(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    let root = app.root.clone();
    std::thread::spawn(move || {
        schedule(Update::Runs(load_runs(&root)));
    });
}

unsafe extern "C" fn on_sessions_refresh(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    let root = app.root.clone();
    std::thread::spawn(move || {
        let sessions = harness_daemon::list_sessions(&root);
        let mut text = String::from("Recent sessions\n\n");
        if sessions.is_empty() {
            text.push_str("No sessions yet. Start a chat turn.\n");
        }
        for session in sessions {
            text.push_str(&format!(
                "{}  grants={} snapshot={}\n",
                session.id,
                session.grants.len(),
                if session.has_snapshot { "yes" } else { "no" }
            ));
        }
        schedule(Update::Sessions(Ok(text)));
    });
}

unsafe extern "C" fn on_session_resume(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    if app.chat_busy {
        return;
    }
    let id = entry_text(app.session_entry).trim().to_string();
    if id.is_empty() {
        set_chat_status(app, "enter a session id to resume");
        return;
    }
    app.session = Some(id.clone());
    set_chat_status(app, &format!("resuming session {id}; send the next prompt"));
    app.chat_append(&format!(
        "Resuming session {id}. The next prompt continues it.\n\n"
    ));
}

unsafe extern "C" fn on_sim_load(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    let requested = entry_text(app.sim_entry).trim().to_string();
    if requested.is_empty() {
        app.sim_text = "Enter a run id whose SIM ledger you want to read.\n".into();
        set_buffer_text(app.sim_buffer, &app.sim_text);
        return;
    }
    let root = app.root.clone();
    std::thread::spawn(move || {
        let path = sim_ledger_path(&root, &requested);
        let result = harness_sim::load_record(&path)
            .map(|record| render_sim(&record, &path))
            .map_err(|error| format!("{}: {error}", path.display()));
        schedule(Update::Sim(result));
    });
}

unsafe extern "C" fn on_provider_test(_button: *mut c_void, _data: *mut c_void) {
    std::thread::spawn(move || {
        let result = match harness_provider::resolve() {
            None => Err(
                "No provider configured. Export OPENAI_API_KEY / DEEPSEEK_API_KEY / \
                 ANTHROPIC_API_KEY, or save ~/.config/sim_harn/provider.json (0600)."
                    .to_string(),
            ),
            Some(resolved) => {
                let tools = harness_tools::catalog();
                match harness_provider::complete(
                    &resolved.config,
                    "Reply with the single word: pong",
                    &tools,
                ) {
                    Ok(reply) => Ok(format!(
                        "Test reply: {}\n[model {} · tokens in {} out {} · tool calls {}]",
                        reply.text.trim(),
                        resolved.config.model,
                        reply.tokens_in,
                        reply.tokens_out,
                        reply.tool_calls.len()
                    )),
                    Err(error) => Err(format!("Test failed: {error}")),
                }
            }
        };
        schedule(Update::Provider(result));
    });
}

unsafe extern "C" fn idle_trampoline(data: *mut c_void) -> c_int {
    let update = Box::from_raw(data as *mut Update);
    let app = &mut *APP.load(Ordering::SeqCst);
    match *update {
        Update::Chat(slot) => {
            let result = slot.lock().ok().and_then(|mut guard| guard.take());
            app.chat_busy = false;
            gtk_widget_set_sensitive(app.chat_send, 1);
            gtk_widget_set_sensitive(app.chat_stop, 0);
            match result {
                Some(Ok(done)) => {
                    app.session = Some(done.session_id.clone());
                    let reply = done.text.unwrap_or_else(|| "(no reply text)".into());
                    let reason = done.reason;
                    app.chat_append(&format!(
                        "**sim_harn:** {reply}\n\n[status: {} · {} · turns {} · tool calls {} · steps {} · {} ms · {} in / {} out tokens · ~${:.4}{}]\n[run {} · session {}]\n\n",
                        done.status, reason, done.turns, done.tool_calls, done.steps,
                        done.duration_ms, done.tokens_in, done.tokens_out,
                        done.estimated_cost_usd,
                        if done.approvals_required > 0 {
                            format!(" · {} approval(s): enter a prefix below", done.approvals_required)
                        } else {
                            String::new()
                        },
                        done.run_id, done.session_id
                    ));
                    if let Some(pending) = done.pending_approvals.first() {
                        if let Some(command) = pending
                            .arguments
                            .get("command")
                            .and_then(|value| value.as_str())
                        {
                            set_entry_text(app.approval_entry, command);
                            set_chat_status(
                                app,
                                &format!(
                                    "approval needed for {}: {} — click Approve",
                                    pending.tool, command
                                ),
                            );
                        } else {
                            set_entry_text(app.approval_entry, &pending.tool);
                            set_chat_status(
                                app,
                                &format!("approval needed for {} — click Approve", pending.tool),
                            );
                        }
                    } else {
                        set_chat_status(
                            app,
                            &format!(
                                "{} · {} turn(s) · {} tool(s) · {} ms · ~${:.4}{}",
                                done.status,
                                done.turns,
                                done.tool_calls,
                                done.duration_ms,
                                done.estimated_cost_usd,
                                if done.approvals_required > 0 {
                                    format!(
                                        " · {} approval(s) need a prefix",
                                        done.approvals_required
                                    )
                                } else {
                                    String::new()
                                }
                            ),
                        );
                    }
                }
                Some(Err(message)) => {
                    app.chat_append(&format!("error: {message}\n\n"));
                    set_chat_status(app, &format!("error: {message}"));
                }
                None => {
                    app.chat_append("error: chat worker lost its result\n\n");
                    set_chat_status(app, "error: chat worker lost its result");
                }
            }
        }
        Update::Progress(text) => set_chat_status(app, &text),
        Update::Runs(result) => match result {
            Ok(text) => {
                app.runs_text = text;
                set_buffer_text(app.runs_buffer, &app.runs_text);
            }
            Err(message) => {
                app.runs_text = format!("error: {message}\n");
                set_buffer_text(app.runs_buffer, &app.runs_text);
            }
        },
        Update::Sessions(result) => match result {
            Ok(text) => {
                app.sessions_text = text;
                set_buffer_text(app.sessions_buffer, &app.sessions_text);
            }
            Err(message) => {
                app.sessions_text = format!("error: {message}\n");
                set_buffer_text(app.sessions_buffer, &app.sessions_text);
            }
        },
        Update::Sim(result) => match result {
            Ok(text) => {
                app.sim_text = text;
                set_buffer_text(app.sim_buffer, &app.sim_text);
            }
            Err(message) => {
                app.sim_text = format!("error: {message}\n");
                set_buffer_text(app.sim_buffer, &app.sim_text);
            }
        },
        Update::Provider(result) => {
            let text = match result {
                Ok(text) => text,
                Err(message) => format!("error: {message}"),
            };
            app.provider_text.push_str("\n\n");
            app.provider_text.push_str(&text);
            set_buffer_text(app.provider_buffer, &app.provider_text);
        }
    }
    G_SOURCE_REMOVE
}

fn chat_done(outcome: ChatOutcome) -> ChatDone {
    ChatDone {
        text: outcome.text,
        reason: outcome.reason,
        status: outcome.status,
        session_id: outcome.session_id,
        run_id: outcome.run_id.to_string(),
        turns: outcome.turns,
        tool_calls: outcome.tool_calls,
        steps: outcome.steps.len(),
        duration_ms: outcome.duration_ms,
        tokens_in: outcome.tokens_in,
        tokens_out: outcome.tokens_out,
        estimated_cost_usd: outcome.estimated_cost_usd,
        approvals_required: outcome.approvals_required,
        pending_approvals: outcome.pending_approvals.clone(),
    }
}

fn load_runs(root: &Path) -> Result<String, String> {
    let dir = root.join(".sim_harn").join("runs");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) => {
            return Ok(format!(
                "No runs directory at {}.\n({error})\n\nStart a chat turn first.\n",
                dir.display()
            ))
        }
    };
    let mut rows: Vec<(i64, String)> = Vec::new();
    for entry in entries.flatten() {
        let run_dir = entry.path();
        let manifest_path = run_dir.join("manifest.json");
        let Ok(text) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let manifest: RunManifest = match serde_json::from_str(&text) {
            Ok(manifest) => manifest,
            Err(error) => {
                rows.push((
                    0,
                    format!(
                        "{}: unreadable manifest ({error})\n",
                        run_dir.file_name().unwrap_or_default().to_string_lossy()
                    ),
                ));
                continue;
            }
        };
        let trace_path = run_dir.join("trace.jsonl");
        let trace = std::fs::read_to_string(&trace_path).unwrap_or_default();
        let records = trace.lines().filter(|line| !line.trim().is_empty()).count();
        let last_type = trace
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .and_then(|value| {
                value
                    .get("type")
                    .and_then(|kind| kind.as_str())
                    .map(str::to_string)
            });
        let status = match last_type.as_deref() {
            Some("run_finished") => "finished",
            Some("budget_exhausted") => "budget exhausted",
            Some("loop_stalled") => "stalled",
            Some(other) => other,
            None if records > 0 => "running (no terminal record)",
            None => "queued (no trace)",
        };
        let mut rendered = String::new();
        rendered.push_str(&format!("{}  [{}]\n", manifest.run_id, status));
        rendered.push_str(&format!("    task: {}\n", one_line(&manifest.task, 240)));
        rendered.push_str(&format!(
            "    domain: {} · split {:?} · policy {}/{}\n",
            manifest.domain, manifest.split, manifest.policy.provider, manifest.policy.model
        ));
        rendered.push_str(&format!(
            "    created: {} · trace records: {}\n",
            manifest.created_at, records
        ));
        if let Some(parent) = &manifest.parent_run_id {
            rendered.push_str(&format!("    parent: {parent}\n"));
        }
        rows.push((manifest.created_at, rendered));
    }
    if rows.is_empty() {
        return Ok(format!(
            "No runs under {}.\n\nStart one from the Chat tab.\n",
            dir.display()
        ));
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.0));
    let mut out = format!("Runs in {} ({}):\n\n", dir.display(), rows.len());
    for (_, row) in rows {
        out.push_str(&row);
        out.push('\n');
    }
    Ok(out)
}

fn sim_ledger_path(root: &Path, requested: &str) -> PathBuf {
    let path = Path::new(requested);
    if path.is_absolute() || requested.ends_with(".json") || requested.contains('/') {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        }
    } else {
        root.join(".sim_harn")
            .join("sim")
            .join(format!("{requested}.json"))
    }
}

fn render_sim(record: &SimRecord, path: &Path) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(out, "SIM ledger {}", path.display());
    let _ = writeln!(
        out,
        "version {} · nextId {} · problems {} · aliases {}",
        record.v,
        record.next_id,
        record.problems.len(),
        record.aliases.len()
    );
    if let Some(carried) = &record.carried_from {
        let _ = writeln!(
            out,
            "carried from {} (domain {}) into {}",
            carried.arm, carried.domain, carried.into
        );
    }
    if !record.aliases.is_empty() {
        let _ = writeln!(out, "aliases:");
        for (from, into) in &record.aliases {
            let _ = writeln!(out, "  {from} -> {into}");
        }
    }
    for problem in &record.problems {
        let _ = writeln!(out, "\n{} — {}", problem.id, problem.name);
        let _ = writeln!(
            out,
            "  opened round {} · {} attempt(s)",
            problem.opened_round,
            problem.attempts.len()
        );
        for attempt in &problem.attempts {
            let _ = writeln!(
                out,
                "  [{}] round {} sample {} · accepted={} backfilled={} · {}/{} · domain {}",
                attempt.attempt_id,
                attempt.round,
                attempt.sample,
                attempt.accepted,
                attempt.backfilled,
                attempt.passed,
                attempt.total,
                attempt.domain
            );
            let _ = writeln!(out, "      what: {}", one_line(&attempt.what, 300));
            if !attempt.files.is_empty() {
                let _ = writeln!(out, "      files: {}", attempt.files.join(", "));
            }
            if !attempt.predicted.is_empty() {
                let _ = writeln!(out, "      predicted: {}", case_list(&attempt.predicted));
            }
            if !attempt.fixed.is_empty() {
                let _ = writeln!(out, "      fixed: {}", case_list(&attempt.fixed));
            }
            if !attempt.missed.is_empty() {
                let _ = writeln!(out, "      missed: {}", case_list(&attempt.missed));
            }
            let _ = writeln!(
                out,
                "      provenance: run {} · domain {} · round {} · {}/{}",
                attempt.provenance.run_id,
                attempt.provenance.domain,
                attempt.provenance.round,
                attempt.provenance.policy.provider,
                attempt.provenance.policy.model
            );
        }
    }
    out
}

fn case_list(cases: &[harness_schema::CaseId]) -> String {
    cases
        .iter()
        .map(|case| case.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn provider_status() -> String {
    match harness_provider::resolve() {
        None => "Provider: not configured\n\n\
                 Export OPENAI_API_KEY / DEEPSEEK_API_KEY / ANTHROPIC_API_KEY, or save\n\
                 ~/.config/sim_harn/provider.json (mode 0600). The key is never displayed.\n"
            .to_string(),
        Some(resolved) => {
            let config = &resolved.config;
            format!(
                "Provider: {:?}\nModel: {}\nBase URL: {}\nKey source: {:?}\nAPI key: present (redacted)\nMax tokens: {}\n\n\
                 Test sends a one-word prompt; the reply is appended below.",
                config.kind,
                config.model,
                config.base_url,
                resolved.source,
                config.max_tokens
            )
        }
    }
}

fn one_line(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let mut shortened = flat.chars().take(max_chars).collect::<String>();
        shortened.push('…');
        shortened
    }
}

unsafe fn style_widget(widget: *mut c_void, name: &str) {
    gtk_widget_set_name(widget, cstring(name).as_ptr());
}

unsafe fn margins(widget: *mut c_void, margin: c_int) {
    gtk_widget_set_margin_start(widget, margin);
    gtk_widget_set_margin_end(widget, margin);
    gtk_widget_set_margin_top(widget, margin);
    gtk_widget_set_margin_bottom(widget, margin);
}

unsafe fn install_css() {
    let css = r#"
window { background-color: #0b1220; color: #e5e7eb; }
notebook { background-color: #0b1220; }
notebook header { background-color: #0f172a; border-bottom: 1px solid #1e293b; }
notebook tab { padding: 9px 18px; color: #94a3b8; font-weight: 600; }
notebook tab:checked { color: #5eead4; box-shadow: inset 0 -2px 0 #14b8a6; }
button { padding: 7px 14px; border-radius: 8px; border: 1px solid #334155; background-image: none; background-color: #1e293b; color: #e2e8f0; }
button:hover { background-color: #334155; }
button:disabled { color: #475569; background-color: #0f172a; }
entry { background-color: #0b1220; color: #e2e8f0; border: 1px solid #1e293b; border-radius: 8px; padding: 7px; }
textview text { background-color: #0b1220; color: #e2e8f0; }
label#title { font-size: 20px; font-weight: 800; color: #f8fafc; }
label#subtitle { color: #64748b; font-size: 12px; }
label#status { color: #94a3b8; font-family: monospace; font-size: 12px; }
box#brand { padding: 14px 18px 10px 18px; background-color: #0f172a; }
textview#chat { padding: 10px 12px; }
textview#chat text { font-size: 13.5px; color: #e5e7eb; }
notebook tab:hover { color: #cbd5e1; }
entry:focus { border-color: #14b8a6; }
button:active { background-color: #0f766e; color: #f0fdfa; }
scrollbar slider { background-color: #1e293b; border-radius: 6px; }
"#;
    let provider = gtk_css_provider_new();
    if provider.is_null() {
        return;
    }
    gtk_css_provider_load_from_data(provider, cstring(css).as_ptr(), -1, std::ptr::null_mut());
    let screen = gdk_screen_get_default();
    if !screen.is_null() {
        gtk_style_context_add_provider_for_screen(
            screen,
            provider,
            GTK_STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

unsafe fn build_ui(app: &mut App, data: *mut c_void) {
    let window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
    gtk_window_set_title(window, cstring("sim_harn — native harness").as_ptr());
    gtk_window_set_default_size(window, 1180, 820);
    connect(
        window,
        "destroy",
        on_destroy as *const (),
        std::ptr::null_mut(),
    );

    let shell = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
    let brand = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 12);
    style_widget(brand, "brand");
    let title = gtk_label_new(cstring("sim_harn").as_ptr());
    style_widget(title, "title");
    let subtitle = gtk_label_new(cstring("native coding harness · loop · tools · trace").as_ptr());
    style_widget(subtitle, "subtitle");
    gtk_box_pack_start(brand, title, 0, 0, 0);
    gtk_box_pack_start(brand, subtitle, 0, 0, 0);
    gtk_box_pack_start(shell, brand, 0, 0, 0);

    let notebook = gtk_notebook_new();
    gtk_box_pack_start(shell, notebook, 1, 1, 0);
    gtk_container_add(window, shell);

    // Chat ---------------------------------------------------------------
    let chat_page = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
    margins(chat_page, 16);
    let (chat_scroll, chat_view, chat_buffer) = chat_text_area();
    gtk_box_pack_start(chat_page, chat_scroll, 1, 1, 0);

    let chat_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
    let chat_entry = gtk_entry_new();
    let chat_new = gtk_button_new_with_label(cstring("New").as_ptr());
    let chat_send = gtk_button_new_with_label(cstring("Send").as_ptr());
    let chat_stop = gtk_button_new_with_label(cstring("Stop").as_ptr());
    gtk_widget_set_sensitive(chat_stop, 0);
    let approval_entry = gtk_entry_new();
    let chat_approve = gtk_button_new_with_label(cstring("Approve").as_ptr());
    gtk_box_pack_start(chat_row, chat_entry, 1, 1, 0);
    gtk_box_pack_start(chat_row, chat_new, 0, 0, 0);
    gtk_box_pack_start(chat_row, chat_send, 0, 0, 0);
    gtk_box_pack_start(chat_row, chat_stop, 0, 0, 0);
    let approval_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
    gtk_box_pack_start(approval_row, approval_entry, 1, 1, 0);
    gtk_box_pack_start(approval_row, chat_approve, 0, 0, 0);
    gtk_box_pack_start(chat_page, approval_row, 0, 0, 0);
    gtk_widget_set_no_show_all(approval_row, 1);
    gtk_widget_set_visible(approval_row, 0);
    gtk_box_pack_start(chat_page, chat_row, 0, 0, 0);
    let chat_status = gtk_label_new(cstring("ready").as_ptr());
    style_widget(chat_status, "status");
    gtk_box_pack_start(chat_page, chat_status, 0, 0, 0);
    gtk_notebook_append_page(notebook, chat_page, tab_label("Chat"));

    // Runs ---------------------------------------------------------------
    let runs_page = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
    margins(runs_page, 16);
    let runs_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
    let runs_refresh = gtk_button_new_with_label(cstring("Refresh").as_ptr());
    gtk_box_pack_start(runs_row, runs_refresh, 0, 0, 0);
    gtk_box_pack_start(runs_page, runs_row, 0, 0, 0);
    let (runs_scroll, runs_buffer) =
        text_area("Press Refresh to list runs from .sim_harn/runs/.\n");
    gtk_box_pack_start(runs_page, runs_scroll, 1, 1, 0);
    gtk_notebook_append_page(notebook, runs_page, tab_label("Runs"));

    // Sessions -----------------------------------------------------------
    let sessions_page = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
    margins(sessions_page, 16);
    let sessions_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
    let sessions_refresh = gtk_button_new_with_label(cstring("Refresh").as_ptr());
    let session_entry = gtk_entry_new();
    let session_resume = gtk_button_new_with_label(cstring("Resume").as_ptr());
    gtk_box_pack_start(sessions_row, sessions_refresh, 0, 0, 0);
    gtk_box_pack_start(sessions_row, session_entry, 1, 1, 0);
    gtk_box_pack_start(sessions_row, session_resume, 0, 0, 0);
    gtk_box_pack_start(sessions_page, sessions_row, 0, 0, 0);
    let (sessions_scroll, sessions_buffer) = text_area(
        "Refresh to list stored sessions, or type an id and Resume.\n\
         The next chat prompt continues that transcript.\n",
    );
    gtk_box_pack_start(sessions_page, sessions_scroll, 1, 1, 0);
    gtk_notebook_append_page(notebook, sessions_page, tab_label("Sessions"));

    // SIM ----------------------------------------------------------------
    let sim_page = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
    margins(sim_page, 16);
    let sim_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
    let sim_entry = gtk_entry_new();
    let sim_load = gtk_button_new_with_label(cstring("Load").as_ptr());
    gtk_box_pack_start(sim_row, sim_entry, 1, 1, 0);
    gtk_box_pack_start(sim_row, sim_load, 0, 0, 0);
    gtk_box_pack_start(sim_page, sim_row, 0, 0, 0);
    let (sim_scroll, sim_buffer) = text_area(
        "Enter a run id (reads .sim_harn/sim/<runId>.json), then Load.\n\
         The ledger renders problems, attempts, predictions, and aliases.\n",
    );
    gtk_box_pack_start(sim_page, sim_scroll, 1, 1, 0);
    gtk_notebook_append_page(notebook, sim_page, tab_label("SIM"));

    // Provider -----------------------------------------------------------
    let provider_page = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
    margins(provider_page, 16);
    let provider_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
    let provider_test = gtk_button_new_with_label(cstring("Test").as_ptr());
    gtk_box_pack_start(provider_row, provider_test, 0, 0, 0);
    gtk_box_pack_start(provider_page, provider_row, 0, 0, 0);
    app.provider_text = provider_status();
    let (provider_scroll, provider_buffer) = text_area(&app.provider_text);
    gtk_box_pack_start(provider_page, provider_scroll, 1, 1, 0);
    gtk_notebook_append_page(notebook, provider_page, tab_label("Provider"));

    // Wire state and signals. All later mutation goes through `data`.
    app.window = window;
    app.chat_history = chat_buffer;
    app.chat_end_mark = if chat_buffer.is_null() {
        std::ptr::null_mut()
    } else {
        let mut end = TextIter([0u8; 512]);
        gtk_text_buffer_get_end_iter(chat_buffer, end.0.as_mut_ptr().cast());
        gtk_text_buffer_create_mark(
            chat_buffer,
            cstring("chat-end").as_ptr(),
            end.0.as_mut_ptr().cast(),
            0,
        )
    };
    app.chat_view = chat_view;
    app.chat_entry = chat_entry;
    app.chat_send = chat_send;
    app.chat_stop = chat_stop;
    app.chat_status = chat_status;
    app.approval_entry = approval_entry;
    app.approval_row = approval_row;
    app.runs_buffer = runs_buffer;
    app.session_entry = session_entry;
    app.sessions_buffer = sessions_buffer;
    app.sim_entry = sim_entry;
    app.sim_buffer = sim_buffer;
    app.provider_buffer = provider_buffer;

    let intro = chat_intro(&app.root);
    app.chat_append(&intro);

    connect(chat_send, "clicked", on_chat_send as *const (), data);
    connect(chat_stop, "clicked", on_chat_stop as *const (), data);
    connect(chat_approve, "clicked", on_chat_approve as *const (), data);
    connect(chat_new, "clicked", on_chat_new as *const (), data);
    connect(runs_refresh, "clicked", on_runs_refresh as *const (), data);
    connect(
        sessions_refresh,
        "clicked",
        on_sessions_refresh as *const (),
        data,
    );
    connect(
        session_resume,
        "clicked",
        on_session_resume as *const (),
        data,
    );
    connect(sim_load, "clicked", on_sim_load as *const (), data);
    connect(
        provider_test,
        "clicked",
        on_provider_test as *const (),
        data,
    );

    gtk_widget_show_all(window);
}

fn main() {
    unsafe {
        if gtk_init_check(std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            eprintln!(
                "sim_harn-desktop: GTK could not initialize (no display?).\n\
                 Set DISPLAY or WAYLAND_DISPLAY, or run the sim_harn CLI instead."
            );
            std::process::exit(1);
        }

        let app = Box::new(App::new(project_root()));
        let app_ptr = Box::into_raw(app);
        APP.store(app_ptr, Ordering::SeqCst);
        install_css();
        build_ui(&mut *app_ptr, app_ptr as *mut c_void);
        gtk_main();
        // The GTK loop has ended; idle callbacks and worker threads die with
        // the process, so the leaked App and its widgets need no teardown.
        std::process::exit(0);
    }
}

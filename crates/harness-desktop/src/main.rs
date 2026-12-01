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
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use harness_daemon::{chat_once_with, ChatOptions, ChatOutcome};
use harness_loop::StepRecord;
use harness_schema::{RunManifest, SimRecord};

mod render;
mod session_meta;

// GTK/GLib enums and constants used by the calls below.
const GTK_WINDOW_TOPLEVEL: c_int = 0;
const GTK_ORIENTATION_HORIZONTAL: c_int = 0;
const GTK_ORIENTATION_VERTICAL: c_int = 1;
const GTK_WRAP_WORD_CHAR: c_int = 3;
const GTK_RESPONSE_ACCEPT: c_int = -3;
const GTK_RESPONSE_CANCEL: c_int = -6;
const GTK_DIALOG_MODAL: c_int = 1;
const GTK_DIALOG_DESTROY_WITH_PARENT: c_int = 2;
const GDK_SHIFT_MASK: c_uint = 1;
const GTK_ACCEL_VISIBLE: c_int = 1;
const G_SOURCE_REMOVE: c_int = 0;
const G_SOURCE_CONTINUE: c_int = 1;
const GTK_STYLE_PROVIDER_PRIORITY_APPLICATION: c_uint = 600;
const GTK_POLICY_AUTOMATIC: c_int = 1;
const GTK_POLICY_NEVER: c_int = 2;
const GTK_REVEALER_TRANSITION_TYPE_SLIDE_LEFT: c_int = 3;
const GTK_REVEALER_TRANSITION_TYPE_SLIDE_UP: c_int = 4;
const RAIL_ZIP_MS: u32 = 220;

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
    fn gtk_paned_new(orientation: c_int) -> *mut c_void;
    fn gtk_paned_pack1(paned: *mut c_void, child: *mut c_void, resize: c_int, shrink: c_int);
    fn gtk_paned_pack2(paned: *mut c_void, child: *mut c_void, resize: c_int, shrink: c_int);
    fn gtk_paned_set_position(paned: *mut c_void, position: c_int);
    fn gtk_paned_get_position(paned: *mut c_void) -> c_int;
    fn gtk_accel_group_new() -> *mut c_void;
    fn gtk_window_add_accel_group(window: *mut c_void, accel_group: *mut c_void);
    fn gtk_widget_add_accelerator(
        widget: *mut c_void,
        accel_signal: *const c_char,
        accel_group: *mut c_void,
        accel_key: c_uint,
        accel_mods: c_uint,
        accel_flags: c_int,
    );
    fn gtk_box_new(orientation: c_int, spacing: c_int) -> *mut c_void;
    fn gtk_box_pack_start(
        box_: *mut c_void,
        child: *mut c_void,
        expand: c_int,
        fill: c_int,
        padding: c_uint,
    );
    fn gtk_button_new_with_label(label: *const c_char) -> *mut c_void;
    fn gtk_button_set_label(button: *mut c_void, label: *const c_char);
    fn gtk_button_set_alignment(button: *mut c_void, xalign: f32, yalign: f32);
    fn gtk_label_new(label: *const c_char) -> *mut c_void;
    fn gtk_label_set_text(label: *mut c_void, text: *const c_char);
    fn gtk_label_set_line_wrap(label: *mut c_void, wrap: c_int);
    fn gtk_label_set_max_width_chars(label: *mut c_void, chars: c_int);
    fn gtk_dialog_new_with_buttons(
        title: *const c_char,
        parent: *mut c_void,
        flags: c_int,
        first_button_text: *const c_char,
        ...
    ) -> *mut c_void;
    fn gtk_dialog_get_content_area(dialog: *mut c_void) -> *mut c_void;
    fn gtk_widget_destroy(widget: *mut c_void);
    fn gtk_widget_grab_focus(widget: *mut c_void);
    fn gtk_entry_new() -> *mut c_void;
    fn gtk_entry_get_text(entry: *mut c_void) -> *const c_char;
    fn gtk_entry_set_text(entry: *mut c_void, text: *const c_char);
    fn gtk_scrolled_window_new(horizontal: *mut c_void, vertical: *mut c_void) -> *mut c_void;
    fn gtk_scrolled_window_set_policy(scroll: *mut c_void, horizontal: c_int, vertical: c_int);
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
    fn gtk_widget_get_visible(widget: *mut c_void) -> c_int;
    fn gtk_widget_set_margin_start(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_margin_end(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_margin_top(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_margin_bottom(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_size_request(widget: *mut c_void, width: c_int, height: c_int);
    fn gtk_widget_get_allocated_width(widget: *mut c_void) -> c_int;
    fn gtk_widget_get_allocated_height(widget: *mut c_void) -> c_int;
    fn gtk_revealer_new() -> *mut c_void;
    fn gtk_revealer_set_transition_type(revealer: *mut c_void, transition: c_int);
    fn gtk_revealer_set_transition_duration(revealer: *mut c_void, duration: c_uint);
    fn gtk_revealer_set_reveal_child(revealer: *mut c_void, reveal: c_int);
    fn gtk_widget_queue_draw(widget: *mut c_void);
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

#[link(name = "cairo")]
#[allow(dead_code)]
extern "C" {
    fn cairo_set_source_rgba(cr: *mut c_void, r: f64, g: f64, b: f64, a: f64);
    fn cairo_paint(cr: *mut c_void);
    fn cairo_arc(cr: *mut c_void, x: f64, y: f64, radius: f64, angle1: f64, angle2: f64);
    fn cairo_fill(cr: *mut c_void);
    fn cairo_new_path(cr: *mut c_void);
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
    fn g_timeout_add(
        interval: u32,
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
    approval_session: Option<String>,
    chat_cancel: Arc<AtomicBool>,
    chat_busy: bool,
    last_prompt: Option<String>,
    session: Option<String>,
    session_generation: u64,
    session_cost_usd: f64,
    /// Optional per-session spend cap in USD from `SIM_HARN_SESSION_COST_CAP`;
    /// `0.0` disables the guard.
    session_cost_cap: f64,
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
    split: *mut c_void,
    activity_pane: *mut c_void,
    activity_buffer: *mut c_void,
    activity_text: String,
    split_open: bool,
    split_position: i32,
    rail_list: *mut c_void,
    rail_cards: Vec<*mut c_void>,
    rail_reveal_h: *mut c_void,
    rail_reveal_v: *mut c_void,
    rail_strip: *mut c_void,
    /// 0 open, 1 closing, 2 closed, 3 opening. Gates clicks mid-flight.
    rail_phase: u8,
}

static APP: AtomicPtr<App> = AtomicPtr::new(std::ptr::null_mut());

enum Update {
    /// The worker stores the turn here; the GTK-thread idle callback takes it.
    Chat(Arc<Mutex<Option<Result<ChatDone, String>>>>),
    /// Session id plus the rendered stored transcript, loaded off-thread. The
    /// generation lets the idle callback drop a load overtaken by a newer pick.
    Transcript {
        generation: u64,
        result: Result<(String, String), String>,
    },
    Progress(String),
    /// Session id plus the daemon's restored-snapshot message, from a worker.
    Undo(Result<(String, String), String>),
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
    duration_ms: u64,
    context_tokens: u32,
    context_window: u32,
    tokens_in: u32,
    tokens_out: u32,
    estimated_cost_usd: f64,
    blocked: u32,
    trace_path: String,
    sim_path: String,
    files_changed: Vec<String>,
    approvals_required: u32,
    pending_approvals: Vec<harness_loop::run_report::PendingApproval>,
}

impl App {
    fn new(root: PathBuf) -> Self {
        // Unset, unparsable, non-finite or non-positive all mean "no cap".
        let session_cost_cap = std::env::var("SIM_HARN_SESSION_COST_CAP")
            .ok()
            .and_then(|raw| raw.trim().parse::<f64>().ok())
            .filter(|cap| cap.is_finite() && *cap > 0.0)
            .unwrap_or(0.0);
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
            approval_session: None,
            chat_cancel: Arc::new(AtomicBool::new(false)),
            chat_busy: false,
            last_prompt: None,
            session: None,
            session_generation: 0,
            session_cost_usd: 0.0,
            session_cost_cap,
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
            split: std::ptr::null_mut(),
            activity_pane: std::ptr::null_mut(),
            activity_buffer: std::ptr::null_mut(),
            activity_text: String::new(),
            split_open: false,
            split_position: 0,
            rail_list: std::ptr::null_mut(),
            rail_cards: Vec::new(),
            rail_reveal_h: std::ptr::null_mut(),
            rail_reveal_v: std::ptr::null_mut(),
            rail_strip: std::ptr::null_mut(),
            rail_phase: 0,
        }
    }

    /// Appends one activity line, trimming from the front on a char boundary
    /// when the log exceeds 32 KiB so the pane stays bounded over long turns.
    fn activity_append(&mut self, text: &str) {
        self.activity_text.push_str(text);
        self.activity_text.push('\n');
        const LIMIT: usize = 32 * 1024;
        if self.activity_text.len() > LIMIT {
            let mut cut = self.activity_text.len() - LIMIT;
            while cut < self.activity_text.len() && !self.activity_text.is_char_boundary(cut) {
                cut += 1;
            }
            self.activity_text.drain(..cut);
        }
        unsafe {
            set_buffer_text(self.activity_buffer, &self.activity_text);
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
    if entry.is_null() {
        return String::new();
    }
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

unsafe fn set_split(app: &mut App) {
    if app.split.is_null() || app.activity_pane.is_null() {
        return;
    }
    if app.split_open {
        gtk_widget_set_no_show_all(app.activity_pane, 0);
        gtk_widget_show_all(app.activity_pane);
        let width = gtk_widget_get_allocated_width(app.split);
        let position = if app.split_position > 0 {
            app.split_position
        } else if width > 0 {
            (width as f64 * 0.62) as c_int
        } else {
            0
        };
        if position > 0 {
            gtk_paned_set_position(app.split, position);
        }
    } else {
        app.split_position = gtk_paned_get_position(app.split);
        gtk_widget_set_no_show_all(app.activity_pane, 1);
        gtk_widget_set_visible(app.activity_pane, 0);
    }
}

unsafe extern "C" fn on_toggle_split(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    app.split_open = !app.split_open;
    set_split(app);
}

unsafe extern "C" fn on_destroy(_window: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    app.window = std::ptr::null_mut();
    app.approval_session = None;
    set_approval_visible(app, false);
    if !app.approval_entry.is_null() {
        set_entry_text(app.approval_entry, "");
    }
    gtk_main_quit();
}

/// Starts a turn for `prompt`: guards against a busy app, records the prompt for
/// an approval retry, and spawns the worker. `_data` is the handler's widget
/// data so callers can forward their own pointer unchanged.
unsafe fn begin_turn(app: &mut App, prompt: String, _data: *mut c_void) {
    if app.chat_busy {
        return;
    }
    if app.session_cost_cap > 0.0 && app.session_cost_usd >= app.session_cost_cap {
        set_chat_status(
            app,
            &format!(
                "session spend cap ${:.2} reached (${:.4}); start a new session or raise SIM_HARN_SESSION_COST_CAP",
                app.session_cost_cap, app.session_cost_usd
            ),
        );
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
    app.activity_append("sent prompt");

    let root = app.root.clone();
    let session = app.session.clone();
    let cancel = Arc::clone(&app.chat_cancel);
    let result_slot: Arc<Mutex<Option<Result<ChatDone, String>>>> = Arc::new(Mutex::new(None));
    let worker_slot = Arc::clone(&result_slot);
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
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
            chat_once_with(&root, &prompt, session.as_deref(), None, options)
                .map(chat_done)
                .map_err(|error| error.to_string())
        }));
        let result = match outcome {
            Ok(result) => result,
            Err(payload) => Err(format!(
                "chat worker panicked: {}",
                panic_payload_message(payload.as_ref())
            )),
        };
        if let Ok(mut slot) = worker_slot.lock() {
            *slot = Some(result);
        }
        schedule(Update::Chat(worker_slot));
    });
}

unsafe extern "C" fn on_chat_send(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    let prompt = entry_text(app.chat_entry).trim().to_string();
    if prompt.is_empty() {
        return;
    }
    begin_turn(app, prompt, data);
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_string()
    }
}

unsafe extern "C" fn on_chat_stop(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    if !app.chat_busy {
        return;
    }
    app.chat_cancel.store(true, Ordering::SeqCst);
    set_chat_status(app, "stopping after the current tool call…");
    app.activity_append("stop requested");
}

/// Grants `prefix` for the active session, refusing when a pending approval was
/// requested by a different session. Shared by the Approve button and the
/// approval dialog; returns the number of grants written.
unsafe fn grant_approval(app: &mut App, prefix: &str) -> Result<usize, String> {
    if let Some(requested) = app.approval_session.clone() {
        if app.session.as_deref() != Some(requested.as_str()) {
            return Err(format!(
                "approval belongs to session {requested}; current session is {}",
                app.session.as_deref().unwrap_or("none")
            ));
        }
    }
    let Some(session) = app.session.clone() else {
        return Err("no session to approve".into());
    };
    if app.chat_busy {
        return Err("wait for the running turn before approving".into());
    }
    let root = app.root.clone();
    let grants = harness_daemon::chat::approve_session(&root, &session, prefix)
        .map_err(|error| error.to_string())?;
    let count = grants.len();
    app.approval_session = None;
    if !app.approval_entry.is_null() {
        set_entry_text(app.approval_entry, "");
    }
    set_chat_status(
        app,
        &format!("approved {prefix:?}; grants: {count} · send the prompt again"),
    );
    set_approval_visible(app, false);
    Ok(count)
}

unsafe extern "C" fn on_chat_approve(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    let prefix = entry_text(app.approval_entry).trim().to_string();
    if prefix.is_empty() {
        set_chat_status(app, "enter an approval prefix or tool name");
        return;
    }
    app.approval_session = app.session.clone();
    match grant_approval(app, &prefix) {
        Ok(_) => {
            if let Some(prompt) = app.last_prompt.clone() {
                set_chat_status(app, "approved · retrying turn");
                begin_turn(app, prompt, data);
            }
        }
        Err(error) => set_chat_status(app, &format!("approval failed: {error}")),
    }
}

/// Shows a non-modal dialog naming the tool, reason and command for `pending`.
/// The dialog owns an `ApprovalRequest` and grants from its `"response"`
/// handler, so no nested loop runs inside the idle callback and no `&mut App`
/// borrow spans a GTK event iteration.
unsafe fn prompt_approval(
    app: &mut App,
    pending: &harness_loop::run_report::PendingApproval,
    pending_count: usize,
) {
    if app.window.is_null() {
        return;
    }
    let prefix = pending
        .arguments
        .get("command")
        .and_then(|value| value.as_str())
        .unwrap_or(pending.tool.as_str())
        .to_string();
    app.activity_append(&format!("approval needed: {} {}", pending.tool, prefix));
    let title = cstring("Approval needed");
    let approve = cstring("Approve & retry");
    let cancel = cstring("Cancel");
    let dialog = gtk_dialog_new_with_buttons(
        title.as_ptr(),
        app.window,
        GTK_DIALOG_MODAL | GTK_DIALOG_DESTROY_WITH_PARENT,
        approve.as_ptr(),
        GTK_RESPONSE_ACCEPT,
        cancel.as_ptr(),
        GTK_RESPONSE_CANCEL,
        std::ptr::null::<c_char>(),
    );
    if dialog.is_null() {
        return;
    }
    let content = gtk_dialog_get_content_area(dialog);
    if !content.is_null() {
        let mut body = format!(
            "Approval needed\n\nTool: {}\nReason: {}\n\nCommand / prefix:\n{}",
            pending.tool, pending.reason, prefix
        );
        if pending_count > 1 {
            body.push_str(&format!(" · {pending_count} pending"));
        }
        let body = cstring(&body);
        let hint = cstring(
            "The grant is stored for this session and the current prompt retries automatically.",
        );
        let list = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
        if !list.is_null() {
            let label = gtk_label_new(body.as_ptr());
            if !label.is_null() {
                gtk_label_set_line_wrap(label, 1);
                gtk_label_set_max_width_chars(label, 72);
                gtk_box_pack_start(list, label, 0, 0, 8);
            }
            let note = gtk_label_new(hint.as_ptr());
            if !note.is_null() {
                gtk_label_set_line_wrap(note, 1);
                gtk_label_set_max_width_chars(note, 72);
                style_widget(note, "subtitle");
                gtk_box_pack_start(list, note, 0, 0, 8);
            }
            gtk_container_add(content, list);
        }
    }
    let request = Box::into_raw(Box::new(ApprovalRequest {
        app: app as *mut App as *mut c_void,
        prefix,
        session: app.session.clone(),
    }));
    connect(
        dialog,
        "response",
        on_approval_response as *const (),
        request as *mut c_void,
    );
    app.approval_session = app.session.clone();
    gtk_widget_show_all(dialog);
}

/// Boxed per-dialog state: the response handler reads it back, then grants
/// only if the active session is still the one that requested the approval.
struct ApprovalRequest {
    app: *mut c_void,
    prefix: String,
    session: Option<String>,
}

unsafe extern "C" fn on_approval_response(dialog: *mut c_void, response: c_int, data: *mut c_void) {
    let request = Box::from_raw(data as *mut ApprovalRequest);
    gtk_widget_destroy(dialog);
    let app = app_mut(request.app);
    if app.window.is_null() {
        return;
    }
    if response != GTK_RESPONSE_ACCEPT {
        set_chat_status(app, "approval cancelled");
        return;
    }
    if app.session != request.session {
        set_chat_status(
            app,
            &format!(
                "approval belongs to session {}; current session is {}",
                request.session.as_deref().unwrap_or("none"),
                app.session.as_deref().unwrap_or("none")
            ),
        );
        return;
    }
    match grant_approval(app, &request.prefix) {
        Ok(_) => {
            app.chat_append(&format!("**Approved:** `{}`\n\n", request.prefix));
            if app.session == request.session {
                if let Some(prompt) = app.last_prompt.clone() {
                    set_chat_status(app, "approved · retrying turn");
                    begin_turn(app, prompt, request.app);
                }
            }
        }
        Err(error) => set_chat_status(app, &format!("approval failed: {error}")),
    }
}

/// Restores the session's pre-run snapshot on a worker so the GTK thread never
/// blocks on the filesystem. Ignores clicks with no session or mid-turn.
unsafe extern "C" fn on_chat_undo(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    if app.chat_busy {
        return;
    }
    let Some(session) = app.session.clone() else {
        set_chat_status(app, "no session to undo");
        return;
    };
    let root = app.root.clone();
    app.activity_append(&format!("undo requested for {session}"));
    set_chat_status(app, "restoring snapshot…");
    let worker_session = session.clone();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            harness_daemon::chat::undo_session(&root, &worker_session)
                .map(|message| (worker_session.clone(), message))
                .map_err(|error| error.to_string())
        }));
        let result = match outcome {
            Ok(result) => result,
            Err(payload) => Err(format!(
                "undo worker panicked: {}",
                panic_payload_message(payload.as_ref())
            )),
        };
        schedule(Update::Undo(result));
    });
}

unsafe extern "C" fn on_chat_new(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    if app.chat_busy {
        return;
    }
    app.session = None;
    app.session_generation = app.session_generation.wrapping_add(1);
    app.session_cost_usd = 0.0;
    app.approval_session = None;
    set_approval_visible(app, false);
    if !app.approval_entry.is_null() {
        set_entry_text(app.approval_entry, "");
    }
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
    app.session_generation = app.session_generation.wrapping_add(1);
    app.approval_session = None;
    set_approval_visible(app, false);
    if !app.approval_entry.is_null() {
        set_entry_text(app.approval_entry, "");
    }
    set_chat_status(app, &format!("resuming session {id}; send the next prompt"));
    app.chat_append(&format!(
        "Resuming session {id}. The next prompt continues it.\n\n"
    ));
}

/// One leaked pick per session button: the widget outlives the stack that made
/// it, and the app itself lives until the process exits, so no cleanup runs.
struct SessionPick {
    app: *mut c_void,
    id: String,
}

unsafe extern "C" fn on_session_pick(_button: *mut c_void, data: *mut c_void) {
    let pick = &*(data as *const SessionPick);
    let app = app_mut(pick.app);
    if app.chat_busy {
        return;
    }
    let id = pick.id.clone();
    app.session = Some(id.clone());
    app.session_generation = app.session_generation.wrapping_add(1);
    let generation = app.session_generation;
    app.approval_session = None;
    set_approval_visible(app, false);
    if !app.approval_entry.is_null() {
        set_entry_text(app.approval_entry, "");
    }
    set_chat_status(app, &format!("loading session {id}…"));
    let root = app.root.clone();
    std::thread::spawn(move || {
        let result = harness_daemon::chat::session_transcript(&root, &id)
            .map_err(|error| error.to_string())
            .map(|text| (id, text));
        schedule(Update::Transcript { generation, result });
    });
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

fn file_mtime_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_else(now_ms)
}

/// One leaked toggle per card: it remembers which details box and arrow it
/// controls. The widgets outlive the stack frame, so no cleanup runs here.
struct CardToggle {
    app: *mut c_void,
    details: *mut c_void,
    arrow: *mut c_void,
}

unsafe extern "C" fn on_card_toggle(_button: *mut c_void, data: *mut c_void) {
    let toggle = &*(data as *const CardToggle);
    // Keep the app reference live so the callback always resolves the same
    // leaked state as the rest of the widgets.
    let _ = app_mut(toggle.app);
    if toggle.details.is_null() || toggle.arrow.is_null() {
        return;
    }
    if gtk_widget_get_visible(toggle.details) != 0 {
        gtk_widget_set_no_show_all(toggle.details, 1);
        gtk_widget_set_visible(toggle.details, 0);
        gtk_button_set_label(toggle.arrow, cstring("▸").as_ptr());
    } else {
        gtk_widget_set_no_show_all(toggle.details, 0);
        gtk_widget_show_all(toggle.details);
        gtk_button_set_label(toggle.arrow, cstring("▾").as_ptr());
    }
}

unsafe fn detail_label(text: &str) -> *mut c_void {
    let label = gtk_label_new(cstring(text).as_ptr());
    style_widget(label, "card-detail");
    gtk_label_set_line_wrap(label, 1);
    gtk_label_set_max_width_chars(label, 30);
    label
}

unsafe fn build_session_card(app: &mut App, data: *mut c_void, id: &str) {
    let session_path = app
        .root
        .join(".sim_harn")
        .join("sessions")
        .join(format!("{id}.json"));
    let Ok(session_json) = std::fs::read_to_string(&session_path) else {
        return;
    };
    let Some(summary) = session_meta::describe(id, &session_json) else {
        return;
    };
    let sim_path = app
        .root
        .join(".sim_harn")
        .join("sim")
        .join(format!("{id}.json"));
    let sim_tail = std::fs::read_to_string(&sim_path)
        .ok()
        .map(|json| session_meta::sim_tail(&json, 3))
        .unwrap_or_default();

    let card = gtk_box_new(GTK_ORIENTATION_VERTICAL, 4);
    style_widget(card, "session-card");

    let header = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
    let arrow = gtk_button_new_with_label(cstring("▸").as_ptr());
    style_widget(arrow, "disclosure");
    let title_text = if summary.description.trim().is_empty() {
        session_meta::short_id(id)
    } else {
        one_line(summary.description.trim(), 24)
    };
    let title = gtk_button_new_with_label(cstring(&title_text).as_ptr());
    style_widget(title, "card-title");
    gtk_button_set_alignment(title, 0.5, 0.5);
    let pick = Box::into_raw(Box::new(SessionPick {
        app: data,
        id: id.to_string(),
    }));
    connect(
        title,
        "clicked",
        on_session_pick as *const (),
        pick as *mut c_void,
    );
    gtk_box_pack_start(header, arrow, 0, 0, 0);
    gtk_box_pack_start(header, title, 1, 1, 0);
    gtk_box_pack_start(card, header, 0, 0, 0);

    let details = gtk_box_new(GTK_ORIENTATION_VERTICAL, 2);
    let age = session_meta::age_label(now_ms(), file_mtime_ms(&session_path));
    let meta = format!(
        "{} · {} · {} events · {} tool calls",
        summary.id, age, summary.events, summary.tools
    );
    gtk_box_pack_start(details, detail_label(&meta), 0, 0, 0);
    if sim_tail.is_empty() {
        gtk_box_pack_start(details, detail_label("No SIM attempts yet"), 0, 0, 0);
    } else {
        for line in &sim_tail {
            gtk_box_pack_start(details, detail_label(line), 0, 0, 0);
        }
    }
    gtk_widget_set_no_show_all(details, 1);
    gtk_widget_set_visible(details, 0);
    gtk_box_pack_start(card, details, 0, 0, 0);

    let toggle = Box::into_raw(Box::new(CardToggle {
        app: data,
        details,
        arrow,
    }));
    connect(
        arrow,
        "clicked",
        on_card_toggle as *const (),
        toggle as *mut c_void,
    );

    gtk_box_pack_start(app.rail_list, card, 1, 1, 0);
    gtk_widget_show_all(card);
    app.rail_cards.push(card);
}

/// Rebuilds the session rail, destroying the previous cards first so an
/// arbitrary number of refreshes never piles up visible widgets.
unsafe fn rebuild_rail(app: &mut App, data: *mut c_void) {
    for card in app.rail_cards.drain(..) {
        if !card.is_null() {
            gtk_widget_destroy(card);
        }
    }
    if app.rail_list.is_null() {
        return;
    }
    let ids = session_ids(&app.root);
    if ids.is_empty() {
        let empty = gtk_label_new(cstring("No sessions yet").as_ptr());
        style_widget(empty, "subtitle");
        gtk_box_pack_start(app.rail_list, empty, 0, 0, 0);
        gtk_widget_show_all(empty);
        app.rail_cards.push(empty);
        return;
    }
    for id in &ids {
        build_session_card(app, data, id);
    }
}

unsafe extern "C" fn on_rail_refresh(_button: *mut c_void, data: *mut c_void) {
    let app = app_mut(data);
    rebuild_rail(app, data);
}

/// Zips the rail away: right-to-left first, then bottom-to-top, leaving a
/// thin strip at the top that can be clicked to bring it back.
unsafe fn close_rail(app: &mut App) {
    if app.rail_phase != 0 {
        return;
    }
    app.rail_phase = 1;
    gtk_revealer_set_reveal_child(app.rail_reveal_h, 0);
    g_timeout_add(RAIL_ZIP_MS + 20, Some(on_rail_step), std::ptr::null_mut());
}

/// Reverses the zip: the rail grows downward out of the strip, then slides
/// in from the right to restore its width.
unsafe fn open_rail(app: &mut App) {
    if app.rail_phase != 2 {
        return;
    }
    app.rail_phase = 3;
    gtk_widget_set_visible(app.rail_strip, 0);
    gtk_revealer_set_reveal_child(app.rail_reveal_v, 1);
    g_timeout_add(RAIL_ZIP_MS + 20, Some(on_rail_step), std::ptr::null_mut());
}

/// Advances one step of the zip. Each timeout source removes itself; the
/// phase gate in `close_rail`/`open_rail` keeps a second click from stacking
/// timers mid-animation.
unsafe extern "C" fn on_rail_step(_data: *mut c_void) -> c_int {
    let app_ptr = APP.load(Ordering::SeqCst);
    if app_ptr.is_null() {
        return G_SOURCE_REMOVE;
    }
    let app = &mut *app_ptr;
    match app.rail_phase {
        1 => {
            gtk_revealer_set_reveal_child(app.rail_reveal_v, 0);
            gtk_widget_set_no_show_all(app.rail_strip, 0);
            gtk_widget_show_all(app.rail_strip);
            app.rail_phase = 2;
        }
        3 => {
            gtk_revealer_set_reveal_child(app.rail_reveal_h, 1);
            app.rail_phase = 0;
        }
        _ => {}
    }
    G_SOURCE_REMOVE
}

unsafe extern "C" fn on_rail_close(_button: *mut c_void, data: *mut c_void) {
    close_rail(app_mut(data));
}

unsafe extern "C" fn on_rail_strip_clicked(_button: *mut c_void, data: *mut c_void) {
    open_rail(app_mut(data));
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
        let result = match sim_ledger_path(&root, &requested) {
            Ok(path) => harness_sim::load_record(&path)
                .map(|record| render_sim(&record, &path))
                .map_err(|error| format!("{}: {error}", path.display())),
            Err(error) => Err(error),
        };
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

/// Reference instant for the animation clock; initialized on first paint.
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Draws the drifting aurora glows and the twinkling sparkles behind everything
/// else. The window's CSS background is transparent, so this painting is what
/// the translucent panels sit on top of.
unsafe extern "C" fn on_background_draw(
    widget: *mut c_void,
    cr: *mut c_void,
    _data: *mut c_void,
) -> c_int {
    if cr.is_null() || widget.is_null() {
        return 0;
    }
    let w = gtk_widget_get_allocated_width(widget) as f64;
    let h = gtk_widget_get_allocated_height(widget) as f64;
    if w <= 0.0 || h <= 0.0 {
        return 0;
    }
    let t = START.elapsed().as_secs_f64();

    // Opaque night base.
    cairo_set_source_rgba(cr, 0.02, 0.04, 0.09, 1.0);
    cairo_paint(cr);

    // Three slow, overlapping aurora glows.
    const AURORA: [(f64, f64, f64, f64); 3] = [
        (0.05, 0.55, 0.55, 0.0),
        (0.25, 0.25, 0.75, 2.1),
        (0.65, 0.25, 0.45, 4.2),
    ];
    for (r, g, b, phase) in AURORA {
        let cx = w * (0.5 + 0.28 * (t * 0.07 + phase).sin());
        let cy = h * (0.5 + 0.22 * (t * 0.05 + phase * 1.7).cos());
        let base = 210.0 + 40.0 * phase.sin();
        let mut step = 0;
        while step < 8 {
            let radius = base * (1.0 - step as f64 * 0.11);
            let alpha = 0.012 + step as f64 * 0.005;
            cairo_set_source_rgba(cr, r, g, b, alpha);
            cairo_arc(cr, cx, cy, radius, 0.0, std::f64::consts::TAU);
            cairo_fill(cr);
            cairo_new_path(cr);
            step += 1;
        }
    }

    // Even sparkle field: an 8×7 stratified grid, each mote drifting inside
    // its own cell so coverage stays uniform without looking like a lattice.
    const COLS: usize = 8;
    const ROWS: usize = 7;
    for i in 0..COLS * ROWS {
        let col = (i % COLS) as f64;
        let row = (i / COLS) as f64;
        let phase = i as f64 * 2.399_963 + 0.7; // golden angle
        let cell_x = (col + 0.5) / COLS as f64;
        let cell_y = (row + 0.5) / ROWS as f64;
        let drift = 0.14 + (i % 4) as f64 * 0.03;
        let x = w * (cell_x + drift * (t * 0.05 + phase).sin() / COLS as f64);
        let y = h * (cell_y + drift * (t * 0.04 + phase * 1.7).cos() / ROWS as f64);
        let alpha = 0.08 + 0.26 * (0.5 + 0.5 * (t * (0.45 + (i % 5) as f64 * 0.08) + phase).sin());
        let radius = 0.9 + (i % 3) as f64 * 0.45;
        let (r, g, b) = match i % 3 {
            0 => (0.80, 0.96, 0.95),
            1 => (0.62, 0.86, 0.96),
            _ => (0.86, 0.82, 1.0),
        };

        cairo_set_source_rgba(cr, r, g, b, alpha * 0.30);
        cairo_arc(cr, x, y, radius * 2.8, 0.0, std::f64::consts::TAU);
        cairo_fill(cr);
        cairo_new_path(cr);

        cairo_set_source_rgba(cr, r, g, b, alpha);
        cairo_arc(cr, x, y, radius, 0.0, std::f64::consts::TAU);
        cairo_fill(cr);
        cairo_new_path(cr);
    }

    // Eight larger, slower twinkles wander the whole window on golden-angle
    // phases, breaking the grid without clustering.
    for i in 0..8 {
        let phase = i as f64 * 2.399_963 + 0.4;
        let x = w * (0.10 + 0.80 * (0.5 + 0.5 * (t * 0.05 + phase).sin()));
        let y = h * (0.08 + 0.84 * (0.5 + 0.5 * (t * 0.045 + phase * 1.9).cos()));
        let alpha = (0.10
            + 0.24 * (0.5 + 0.5 * (t * (0.22 + (i % 3) as f64 * 0.05) + phase).sin()))
        .min(0.38);
        let radius = 1.8 + (i % 3) as f64 * 0.5;

        cairo_set_source_rgba(cr, 0.55, 0.85, 0.85, alpha * 0.25);
        cairo_arc(cr, x, y, radius * 3.0, 0.0, std::f64::consts::TAU);
        cairo_fill(cr);
        cairo_new_path(cr);

        cairo_set_source_rgba(cr, 0.88, 0.98, 0.97, alpha);
        cairo_arc(cr, x, y, radius, 0.0, std::f64::consts::TAU);
        cairo_fill(cr);
        cairo_new_path(cr);
    }

    0
}

/// Requests a repaint every ~33 ms; the draw handler does the rest.
unsafe extern "C" fn on_frame(_data: *mut c_void) -> c_int {
    let app = APP.load(Ordering::SeqCst);
    if !app.is_null() {
        let window = (*app).window;
        if !window.is_null() {
            gtk_widget_queue_draw(window);
        }
    }
    G_SOURCE_CONTINUE
}

unsafe extern "C" fn idle_trampoline(data: *mut c_void) -> c_int {
    let update = Box::from_raw(data as *mut Update);
    let app_ptr = APP.load(Ordering::SeqCst);
    let app = &mut *app_ptr;
    match *update {
        Update::Chat(slot) => {
            let result = slot.lock().ok().and_then(|mut guard| guard.take());
            app.chat_busy = false;
            gtk_widget_set_sensitive(app.chat_send, 1);
            gtk_widget_set_sensitive(app.chat_stop, 0);
            match result {
                Some(Ok(done)) => {
                    app.session = Some(done.session_id.clone());
                    app.session_cost_usd += done.estimated_cost_usd;
                    let session_cost = app.session_cost_usd;
                    let reply = done.text.unwrap_or_else(|| "(no reply text)".into());
                    let reason = done.reason;
                    app.chat_append(&format!(
                        "**sim_harn:** {reply}\n\n---\n_{} · {reason} · turns {} · tools {} · {} ms · {} in / {} out · ~${:.4} · session ~${:.4} · ctx {}/{} · {} file(s)_{}\n_run {} · session {}_\n\n",
                        done.status.clone(),
                        done.turns, done.tool_calls, done.duration_ms,
                        done.tokens_in, done.tokens_out,
                        done.estimated_cost_usd, session_cost,
                        done.context_tokens, done.context_window,
                        done.files_changed.len(),
                        if done.approvals_required > 0 {
                            format!(" · {} approval(s): enter a prefix below", done.approvals_required)
                        } else {
                            String::new()
                        },
                        done.run_id, done.session_id
                    ));
                    app.activity_append(&format!(
                        "{} · {} turn(s) · {} tool call(s) · {} in / {} out tokens · ctx {}/{}{}",
                        done.status,
                        done.turns,
                        done.tool_calls,
                        done.tokens_in,
                        done.tokens_out,
                        done.context_tokens,
                        done.context_window,
                        if done.blocked > 0 {
                            format!(" · {} blocked", done.blocked)
                        } else {
                            String::new()
                        }
                    ));
                    if !done.trace_path.is_empty() {
                        app.activity_append(&format!("trace: {}", done.trace_path));
                    }
                    if !done.sim_path.is_empty() {
                        app.activity_append(&format!("sim: {}", done.sim_path));
                    }
                    if !done.files_changed.is_empty() {
                        let shown = done
                            .files_changed
                            .iter()
                            .take(4)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ");
                        let extra = done.files_changed.len().saturating_sub(4);
                        let listing = if extra > 0 {
                            format!("{shown}, +{extra} more")
                        } else {
                            shown
                        };
                        app.activity_append(&format!("files: {listing}"));
                    }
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
                        set_approval_visible(app, true);
                        app.approval_session = Some(done.session_id.clone());
                        prompt_approval(app, pending, done.pending_approvals.len());
                        if !app.approval_entry.is_null() {
                            gtk_widget_grab_focus(app.approval_entry);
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
                    rebuild_rail(app, app_ptr as *mut c_void);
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
        Update::Transcript { generation, result } => {
            if generation != app.session_generation {
                return G_SOURCE_REMOVE;
            }
            match result {
                Ok((id, text)) => {
                    app.session = Some(id.clone());
                    set_buffer_text(app.chat_history, "");
                    app.chat_append(&format!("**Resumed session** `{id}`\n\n"));
                    app.chat_append(&text);
                    set_chat_status(app, &format!("session {id} loaded"));
                    app.activity_append(&format!("session {id} loaded"));
                }
                Err(message) => {
                    app.session = None;
                    set_chat_status(app, &format!("cannot load session: {message}"));
                    app.activity_append(&format!("session load failed: {message}"));
                }
            }
        }
        Update::Progress(text) => {
            app.activity_append(&format!("· {text}"));
            set_chat_status(app, &text);
        }
        Update::Undo(result) => match result {
            Ok((session, message)) => {
                set_chat_status(app, &format!("restored snapshot {message}"));
                app.activity_append(&format!("undo {session}: restored snapshot {message}"));
            }
            Err(message) => {
                set_chat_status(app, &format!("undo failed: {message}"));
                app.activity_append(&format!("undo failed: {message}"));
            }
        },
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
        duration_ms: outcome.duration_ms,
        context_tokens: outcome.context_tokens,
        context_window: outcome.context_window,
        tokens_in: outcome.tokens_in,
        tokens_out: outcome.tokens_out,
        estimated_cost_usd: outcome.estimated_cost_usd,
        blocked: outcome.blocked,
        trace_path: outcome.trace_path,
        sim_path: outcome.sim_path,
        files_changed: outcome.files_changed,
        approvals_required: outcome.approvals_required,
        pending_approvals: outcome.pending_approvals.clone(),
    }
}

fn session_ids(root: &Path) -> Vec<String> {
    let dir = root.join(".sim_harn").join("sessions");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut items: Vec<(std::time::SystemTime, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        items.push((modified, stem.to_string()));
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.0));
    items.into_iter().take(14).map(|(_, id)| id).collect()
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

fn sim_ledger_path(root: &Path, requested: &str) -> Result<PathBuf, String> {
    let id = requested.trim();
    let valid = !id.is_empty()
        && id != "."
        && id != ".."
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if !valid {
        return Err(format!(
            "invalid SIM ledger id `{requested}`: expected ASCII letters, digits, `-` or `_`"
        ));
    }
    Ok(root
        .join(".sim_harn")
        .join("sim")
        .join(format!("{id}.json")))
}

fn render_sim(record: &SimRecord, path: &Path) -> String {
    use std::fmt::Write;
    let interactive = record
        .problems
        .iter()
        .flat_map(|p| p.attempts.iter())
        .any(|attempt| {
            attempt.domain.eq_ignore_ascii_case("interactive")
                || attempt
                    .provenance
                    .domain
                    .eq_ignore_ascii_case("interactive")
        });
    let mut out = String::new();
    if interactive {
        let _ = writeln!(
            out,
            "SESSION LEDGER — tool-step counts, not harness evidence; improve/run_round refuse this domain.\n"
        );
    }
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
window { background-color: transparent; color: #e5e7eb; }
box#shell { padding: 14px; }
notebook { background-color: rgba(9, 14, 28, 0.55); border-radius: 6px; padding: 6px; box-shadow: 0 6px 18px rgba(0, 0, 0, 0.25); }
notebook header { background-color: rgba(15, 23, 42, 0.55); border-bottom: 1px solid rgba(148, 163, 184, 0.18); border-radius: 4px 4px 0 0; }
notebook tab { padding: 9px 18px; color: rgba(148, 163, 184, 0.9); font-weight: 600; border-radius: 4px; }
notebook tab:checked { color: #5eead4; box-shadow: inset 0 -2px 0 #14b8a6; }
notebook tab:hover { color: #cbd5e1; }
button { padding: 7px 14px; border-radius: 4px; border: 1px solid rgba(148, 163, 184, 0.22); background-image: none; background-color: rgba(30, 41, 59, 0.55); color: #e2e8f0; }
button:hover { background-color: rgba(51, 65, 85, 0.7); }
button:disabled { color: rgba(148, 163, 184, 0.5); background-color: rgba(15, 23, 42, 0.4); border-color: rgba(148, 163, 184, 0.12); }
button:active { background-color: rgba(15, 118, 110, 0.85); color: #f0fdfa; }
entry { background-color: rgba(30, 41, 59, 0.45); color: #e2e8f0; border: 1px solid rgba(148, 163, 184, 0.22); border-radius: 4px; padding: 7px 10px; }
entry:focus { border-color: #14b8a6; }
scrolledwindow, viewport { background-color: transparent; }
textview text { background-color: rgba(8, 13, 26, 0.72); color: #e2e8f0; border-radius: 3px; }
textview#chat { padding: 10px 12px; }
textview#chat text { font-size: 13.5px; background-color: rgba(8, 13, 26, 0.55); border-radius: 5px; color: #e5e7eb; }
label#title { font-size: 20px; font-weight: 800; color: #f8fafc; }
label#subtitle { color: rgba(148, 163, 184, 0.85); font-size: 12px; }
label#status { color: rgba(148, 163, 184, 0.9); font-family: monospace; font-size: 12px; }
box#brand { padding: 14px 18px 10px 18px; background-color: rgba(15, 23, 42, 0.55); border-radius: 4px; box-shadow: 0 6px 18px rgba(0, 0, 0, 0.25); }
box#rail { background-color: #05070a; background-image: linear-gradient(180deg, rgba(16, 20, 28, 0.96), rgba(3, 5, 8, 0.99)); border: 1px solid rgba(148, 163, 184, 0.06); border-radius: 5px; padding: 0; }
scrolledwindow#rail-frame { border: 1px solid rgba(148, 163, 184, 0.16); border-radius: 3px; background-color: transparent; }
box#rail-head { padding: 8px; }
label#rail-title { font-weight: 800; font-size: 13px; color: #e2e8f0; }
box#session-card { background-color: rgba(6, 8, 12, 0.94); border: none; border-bottom: 1px solid rgba(148, 163, 184, 0.10); border-radius: 3px; padding: 9px 10px; }
button#card-title { font-weight: 650; font-size: 12.5px; padding: 4px 6px; background-color: transparent; background-image: none; border: none; border-radius: 3px; box-shadow: none; }
button#card-title:hover { background-color: rgba(51, 65, 85, 0.35); }
button#card-title:active { background-color: rgba(15, 118, 110, 0.55); }
button#disclosure { padding: 0 4px; min-width: 0; min-height: 0; font-size: 11px; color: rgba(148, 163, 184, 0.9); background-color: transparent; background-image: none; border: 1px solid transparent; border-radius: 3px; box-shadow: none; }
button#disclosure:hover { background-color: rgba(51, 65, 85, 0.6); }
button#rail-strip { min-height: 4px; padding: 0; margin: 0; background-color: rgba(148, 163, 184, 0.22); background-image: none; border: none; border-radius: 0; box-shadow: none; }
button#rail-strip:hover { background-color: rgba(148, 163, 184, 0.42); }
button#rail-strip:active { background-color: rgba(94, 234, 212, 0.62); }
label#card-detail { font-size: 11px; color: rgba(148, 163, 184, 0.78); }
scrollbar slider { background-color: rgba(30, 41, 59, 0.8); border-radius: 3px; }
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
    connect(window, "draw", on_background_draw as *const (), data);
    connect(window, "destroy", on_destroy as *const (), data);
    g_timeout_add(33, Some(on_frame), std::ptr::null_mut());
    let accel_group = gtk_accel_group_new();
    gtk_window_add_accel_group(window, accel_group);

    let shell = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
    style_widget(shell, "shell");
    let brand = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 12);
    style_widget(brand, "brand");
    let title = gtk_label_new(cstring("sim_harn").as_ptr());
    style_widget(title, "title");
    let subtitle = gtk_label_new(cstring("native coding harness · loop · tools · trace").as_ptr());
    style_widget(subtitle, "subtitle");
    gtk_box_pack_start(brand, title, 0, 0, 0);
    gtk_box_pack_start(brand, subtitle, 0, 0, 0);
    let split_button = gtk_button_new_with_label(cstring("Split").as_ptr());
    gtk_box_pack_start(brand, split_button, 0, 0, 0);
    gtk_box_pack_start(shell, brand, 0, 0, 0);

    // Thin strip left behind by the zip; full width just under the brand.
    let rail_strip = gtk_button_new_with_label(cstring("").as_ptr());
    style_widget(rail_strip, "rail-strip");
    gtk_widget_set_size_request(rail_strip, -1, 4);
    gtk_widget_set_no_show_all(rail_strip, 1);
    gtk_widget_set_visible(rail_strip, 0);
    gtk_box_pack_start(shell, rail_strip, 0, 1, 0);

    // Body: docked session rail on the left, notebook + Activity pane right.
    let body = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 12);
    margins(body, 12);
    gtk_box_pack_start(shell, body, 1, 1, 0);
    gtk_container_add(window, shell);

    let paned = gtk_paned_new(GTK_ORIENTATION_HORIZONTAL);
    let notebook = gtk_notebook_new();
    gtk_paned_pack1(paned, notebook, 1, 0);

    // Persistent session rail on the left: header controls plus glass cards.
    // Two revealers zip it away horizontally then vertically; the 4px strip
    // under the brand is the reverse affordance.
    let rail = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
    style_widget(rail, "rail");
    gtk_widget_set_size_request(rail, 220, -1);
    let rail_header = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
    let rail_title = gtk_label_new(cstring("Sessions").as_ptr());
    style_widget(rail_title, "rail-title");
    let rail_refresh = gtk_button_new_with_label(cstring("Refresh").as_ptr());
    let rail_close = gtk_button_new_with_label(cstring("✕").as_ptr());
    style_widget(rail_close, "disclosure");
    gtk_box_pack_start(rail_header, rail_title, 1, 1, 0);
    gtk_box_pack_start(rail_header, rail_refresh, 0, 0, 0);
    gtk_box_pack_start(rail_header, rail_close, 0, 0, 0);
    let rail_head = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
    style_widget(rail_head, "rail-head");
    gtk_box_pack_start(rail_head, rail_header, 0, 0, 0);
    let rail_new = gtk_button_new_with_label(cstring("New chat").as_ptr());
    gtk_box_pack_start(rail_head, rail_new, 0, 0, 0);
    gtk_box_pack_start(rail, rail_head, 0, 0, 0);
    let rail_scroll = gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut());
    gtk_scrolled_window_set_policy(rail_scroll, GTK_POLICY_NEVER, GTK_POLICY_AUTOMATIC);
    gtk_widget_set_name(rail_scroll, cstring("rail-frame").as_ptr());
    let rail_list = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
    gtk_container_add(rail_scroll, rail_list);
    gtk_box_pack_start(rail, rail_scroll, 1, 1, 0);

    // Bare column: no fixed width, so once both revealers hide it shrinks to
    // zero and the paned takes over the freed space.
    let rail_col = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
    let rail_reveal_h = gtk_revealer_new();
    gtk_revealer_set_transition_type(rail_reveal_h, GTK_REVEALER_TRANSITION_TYPE_SLIDE_LEFT);
    gtk_revealer_set_transition_duration(rail_reveal_h, RAIL_ZIP_MS);
    let rail_reveal_v = gtk_revealer_new();
    gtk_revealer_set_transition_type(rail_reveal_v, GTK_REVEALER_TRANSITION_TYPE_SLIDE_UP);
    gtk_revealer_set_transition_duration(rail_reveal_v, RAIL_ZIP_MS);
    gtk_container_add(rail_reveal_h, rail);
    gtk_container_add(rail_reveal_v, rail_reveal_h);
    gtk_revealer_set_reveal_child(rail_reveal_h, 1);
    gtk_revealer_set_reveal_child(rail_reveal_v, 1);
    gtk_box_pack_start(rail_col, rail_reveal_v, 1, 1, 0);
    gtk_box_pack_start(body, rail_col, 0, 1, 0);

    gtk_box_pack_start(body, paned, 1, 1, 0);

    // Chat tab: just the transcript column; the rail lives outside the tabs.
    let chat_page = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
    margins(chat_page, 8);
    let (chat_scroll, chat_view, chat_buffer) = chat_text_area();
    gtk_box_pack_start(chat_page, chat_scroll, 1, 1, 0);

    let chat_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
    let chat_entry = gtk_entry_new();
    let chat_new = gtk_button_new_with_label(cstring("New").as_ptr());
    let chat_undo = gtk_button_new_with_label(cstring("Undo").as_ptr());
    let chat_send = gtk_button_new_with_label(cstring("Send").as_ptr());
    let chat_stop = gtk_button_new_with_label(cstring("Stop").as_ptr());
    gtk_widget_set_sensitive(chat_stop, 0);
    let approval_entry = gtk_entry_new();
    let chat_approve = gtk_button_new_with_label(cstring("Approve").as_ptr());
    gtk_box_pack_start(chat_row, chat_entry, 1, 1, 0);
    gtk_box_pack_start(chat_row, chat_new, 0, 0, 0);
    gtk_box_pack_start(chat_row, chat_undo, 0, 0, 0);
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

    // Activity pane ------------------------------------------------------
    let activity_pane = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
    margins(activity_pane, 12);
    let activity_title = gtk_label_new(cstring("Activity").as_ptr());
    style_widget(activity_title, "rail-title");
    gtk_box_pack_start(activity_pane, activity_title, 0, 0, 0);
    let (activity_scroll, activity_buffer) = text_area(
        "Activity log · steps, approvals, sessions, errors.\n\
         Shift+O or the Split button toggles this pane.\n",
    );
    gtk_box_pack_start(activity_pane, activity_scroll, 1, 1, 0);
    gtk_paned_pack2(paned, activity_pane, 0, 0);
    gtk_widget_set_no_show_all(activity_pane, 1);
    gtk_widget_set_visible(activity_pane, 0);

    // Wire state and signals. All later mutation goes through `data`.
    app.window = window;
    app.split = paned;
    app.activity_pane = activity_pane;
    app.activity_buffer = activity_buffer;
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
    app.rail_list = rail_list;
    app.rail_reveal_h = rail_reveal_h;
    app.rail_reveal_v = rail_reveal_v;
    app.rail_strip = rail_strip;

    let intro = chat_intro(&app.root);
    app.chat_append(&intro);
    rebuild_rail(app, data);

    connect(chat_send, "clicked", on_chat_send as *const (), data);
    connect(chat_stop, "clicked", on_chat_stop as *const (), data);
    connect(chat_approve, "clicked", on_chat_approve as *const (), data);
    connect(chat_new, "clicked", on_chat_new as *const (), data);
    connect(chat_undo, "clicked", on_chat_undo as *const (), data);
    connect(rail_new, "clicked", on_chat_new as *const (), data);
    connect(rail_refresh, "clicked", on_rail_refresh as *const (), data);
    connect(rail_close, "clicked", on_rail_close as *const (), data);
    connect(
        rail_strip,
        "clicked",
        on_rail_strip_clicked as *const (),
        data,
    );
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
    connect(split_button, "clicked", on_toggle_split as *const (), data);
    gtk_widget_add_accelerator(
        split_button,
        cstring("clicked").as_ptr(),
        accel_group,
        0x6f,
        GDK_SHIFT_MASK,
        GTK_ACCEL_VISIBLE,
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

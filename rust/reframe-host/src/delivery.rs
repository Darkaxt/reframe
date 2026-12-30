//! One delivery at a time (docs/one-delivery-spec.md): a thread that hands work out finishes, or parks, what it is
//! delivering before it opens workers for the next. Checked in request_worker, open_thread and message_thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use reframe_conpty::event::Event;
use serde_json::{json, Value};

mod book;
mod decide;
#[cfg(test)]
mod tests;

use self::book::{key, Book};
use self::decide::{decide, Ask};
use crate::audit::{field, is_manager, read_threads};
use crate::stage::{issue_name, look, repository, Look};
use crate::tasks::{now_ms, Tasks};

type Post<'a> = &'a mut dyn FnMut(&[u8]) -> bool;
type ReadIssue<'a> = &'a mut dyn FnMut(&str) -> Result<Look, String>;

const FIELDS: [&str; 3] = ["delivers", "previous", "beside"];
const MAX_NAME: usize = 100;

/// The parameters of the tools that hand work out.
pub(crate) fn add_fields(tools: &mut [Value]) {
    for tool in tools {
        let delivers = match tool["name"].as_str() {
            Some("request_worker") => {
                "The delivery (stage, bug fix or release) this work is part of: owner/repo#number, #number (folder's \
                 repository), or a short release name without a GitHub repository. Parts, tests and audit fixes name the \
                 delivery they are for. One is open at a time."
            }
            Some("open_thread") => "As request_worker's. Needed with reason service, optional with owner, not taken with reviewer.",
            Some("message_thread" | "wake_thread") => {
                "Only to your worker, when it gets work for another delivery than its own (as request_worker's)."
            }
            _ => continue,
        };
        let is_worker = tool["name"] == "request_worker";
        let schema = &mut tool["inputSchema"];
        let text = |description: &str| json!({ "type": "string", "description": description });
        schema["properties"]["delivers"] = text(delivers);
        schema["properties"]["previous"] = text(
            "How your open delivery ended, to begin another: \"released: <version or commit>\" or \"parked: <reason>\". \
             The user is shown it.",
        );
        schema["properties"]["beside"] = text(
            "Exception, shown to the user: \"owner: <his words>\" (he asked for both) or \"repair: <released version \
             and what is broken>\" (goes first).",
        );
        if let (true, Some(required)) = (is_worker, schema["required"].as_array_mut()) {
            required.push(json!("delivers"));
        }
    }
}

/// A request that may go on: what the shell gets with it. The shell records the events once it has carried the request
/// out, and nothing of a request that it refuses.
#[derive(Debug, Default)]
pub(crate) struct Checked {
    profile: PathBuf,
    owner: String,
    now_ms: i64,
    delivers: Option<String>,
    events: Vec<Value>,
    lines: Vec<Value>,
    notes: Vec<String>,
}

impl Checked {
    /// Posts the tool's request with the delivery, what changes and the lines the user is shown.
    pub fn send(&self, body: &[u8], post: Post<'_>) -> bool {
        let Ok(mut request) = serde_json::from_slice::<Value>(body) else {
            return post(body);
        };
        if let Some(delivers) = &self.delivers {
            request["delivers"] = json!(delivers);
        }
        if !self.lines.is_empty() {
            request["deliveryLines"] = json!(self.lines);
        }
        if self.events.is_empty() {
            return post(request.to_string().as_bytes());
        }
        let id = request_id();
        request["deliveryRecord"] =
            json!({ "owner": self.owner, "at": self.now_ms, "request": id, "events": self.events });
        // There before the shell can be done with the request.
        let not_written = Event::create(&event_name(&id)).ok();
        let taken = post(request.to_string().as_bytes());
        if taken {
            let sent = Sent {
                id,
                at: Instant::now(),
                not_written,
            };
            pending().insert((self.profile.clone(), self.owner.clone()), sent);
        }
        taken
    }

    /// What the tool's answer says of it.
    pub fn notes(&self) -> String {
        self.notes.iter().map(|note| format!("\n{note}")).collect()
    }
}

/// A request that changes something, until the record shows what became of it.
struct Sent {
    id: String,
    at: Instant,
    /// Signalled by the shell when it is done with the request and could not write that down (Deliveries.Settle).
    not_written: Option<Event>,
}

fn event_name(request: &str) -> String {
    format!("Local\\reframe-delivery-{request}")
}

/// Each owner's last one. A thread's tool server is one process, so it is all in here.
type Pending = HashMap<(PathBuf, String), Sent>;

fn pending() -> MutexGuard<'static, Pending> {
    static PENDING: LazyLock<Mutex<Pending>> = LazyLock::new(Mutex::default);
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How long a request waits for the one before it.
const PATIENCE: Duration = Duration::from_millis(if cfg!(test) { 400 } else { 4_000 });
/// After this a request holds nothing up any more: Reframe was stopped before it carried it out, and nothing changed.
const HOLD: Duration = Duration::from_secs(60);

const NOT_WRITTEN: &str = "Reframe could not write down what became of your last request; this one was judged by the \
                           deliveries recorded before it.";

/// The owner's record, once the shell has settled its last request: what it asks next depends on that. With a warning
/// when the shell could not record that request.
fn settled_book(profile: &Path, owner: &str) -> Result<(std::io::Result<Book>, Option<&'static str>), String> {
    let owned = (profile.to_path_buf(), owner.to_owned());
    let begun = Instant::now();
    loop {
        let book = Book::open(profile, owner);
        let mut pending = pending();
        let (Some(last), Ok(known)) = (pending.get(&owned), &book) else {
            return Ok((book, None));
        };
        let failed = last.not_written.as_ref().is_some_and(Event::is_signalled);
        if known.settled.contains(&last.id) || last.at.elapsed() >= HOLD {
            pending.remove(&owned);
            return Ok((book, None));
        }
        if failed {
            pending.remove(&owned);
            return Ok((book, Some(NOT_WRITTEN)));
        }
        drop(pending);
        if begun.elapsed() >= PATIENCE {
            return Err("Reframe is still carrying out your last request, which changes your deliveries. Ask again in a moment.".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The result of a check with the warning beside it, whether it passes or not.
fn warned(result: Result<Checked, String>, warning: Option<&str>) -> Result<Checked, String> {
    let Some(warning) = warning else {
        return result;
    };
    match result {
        Ok(mut checked) => {
            checked.notes.push(warning.into());
            Ok(checked)
        }
        Err(text) => Err(format!("{text}\n{warning}")),
    }
}

fn text<'a>(arguments: &'a Value, name: &str) -> Option<&'a str> {
    let text = arguments.get(name).and_then(Value::as_str).map(str::trim);
    text.filter(|text| !text.is_empty())
}

/// The full name of the delivery that `given` names, with the repository of `folder`.
fn full_name(
    given: &str,
    folder: &str,
    book: &Book,
    repository: &dyn Fn(&Path) -> Option<String>,
) -> Result<String, String> {
    if given.contains(char::is_control) || given.chars().count() > MAX_NAME {
        return Err(format!("delivers is one line of at most {MAX_NAME} characters."));
    }
    let name = given.split_whitespace().collect::<Vec<_>>().join(" ");
    let known = |name: String| match book.find(&key(&name)) {
        Some(open) => open.name.clone(),
        None => name,
    };
    let path = name.strip_prefix("https://github.com/").unwrap_or(&name);
    if let Some(issue) = issue_name(&path.replacen("/issues/", "#", 1)) {
        return Ok(known(issue));
    }
    let number = name.strip_prefix('#').unwrap_or(&name);
    let is_number = number.parse::<u64>().is_ok_and(|n| n > 0);
    if !is_number && !name.contains(' ') && name.contains('#') {
        return Err("Write delivers as owner/repo#number.".into());
    }
    if book.find(&key(&name)).is_some() {
        return Ok(known(name));
    }
    match repository(Path::new(folder)) {
        Some(repo) if is_number => issue_name(&format!("{repo}#{number}"))
            .map(known)
            .ok_or_else(|| "Write delivers as owner/repo#number.".into()),
        Some(repo) => Err(format!(
            "The folder's repository is {repo}: name the issue of this delivery, {repo}#number (create one if there is \
             none). For work outside that repository name its own issue, or give its folder."
        )),
        None if name.starts_with('#') => Err(format!(
            "No GitHub repository was found for the folder; write delivers as owner/repo{name}."
        )),
        None => Ok(name),
    }
}

/// The threads listed under `owner`.
fn mine<'a>(threads: &'a [Value], owner: &'a str) -> impl Iterator<Item = &'a Value> {
    let parent = |thread: &'a Value| thread.get("parent").unwrap_or(&thread["openedBy"]).as_str();
    threads.iter().filter(move |thread| parent(thread) == Some(owner))
}

/// The delivery a thread works for: the one it was given to last, else the one it was opened for.
fn delivery_of<'a>(thread: &'a Value, book: &'a Book) -> Option<&'a str> {
    let moved = book.moved.get(field(thread, "id")).map(String::as_str);
    moved.or(thread["delivers"].as_str()).filter(|name| !name.is_empty())
}

/// `Its workers: "A" (busy), "B" (idle, paused).`
fn workers_of(id: &str, threads: &[Value], owner: &str, book: &Book) -> String {
    let own = mine(threads, owner).filter(|thread| delivery_of(thread, book).is_some_and(|name| key(name) == id));
    let listed: Vec<String> = own
        .map(|thread| {
            let paused = if thread["paused"].is_string() { ", paused" } else { "" };
            let waits = thread["waitsFor"]["text"].as_str();
            let waits = waits.map_or(String::new(), |what| format!(", waits for {what}"));
            format!(
                "\"{}\" ({}{paused}{waits})",
                field(thread, "name"),
                field(thread, "status")
            )
        })
        .collect();
    if listed.is_empty() {
        "None of its workers is listed.".into()
    } else {
        format!("Its workers: {}.", listed.join(", "))
    }
}

/// Unlike any other request's: each thread's tool server is a process of its own and answers one request at a time.
fn request_id() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    format!("{:x}-{:x}", now.unwrap_or_default().as_nanos(), std::process::id())
}

/// What a check needs beside the request's own words.
struct Caller<'a> {
    profile: &'a Path,
    owner: &'a str,
    threads: &'a [Value],
    now_ms: i64,
}

/// Checks a request that hands out work for `given`, in `folder`.
fn check(
    caller: &Caller<'_>,
    book: std::io::Result<Book>,
    arguments: &Value,
    given: &str,
    folder: &str,
    issue: ReadIssue<'_>,
) -> Result<Checked, String> {
    let mut checked = Checked {
        profile: caller.profile.to_path_buf(),
        owner: caller.owner.to_owned(),
        now_ms: caller.now_ms,
        ..Checked::default()
    };
    let (previous, beside) = (text(arguments, "previous"), text(arguments, "beside"));
    let book = match book {
        Ok(book) => book,
        // Without the record nothing is refused, and the user still sees what was said.
        Err(e) => {
            let name = full_name(given, folder, &Book::default(), &repository).unwrap_or_else(|_| key(given));
            for (kind, said) in [("ended", previous), ("beside", beside)] {
                if let Some(line) = said {
                    checked
                        .lines
                        .push(json!({ "kind": kind, "delivery": "", "for": name, "line": line }));
                }
            }
            checked.delivers = Some(name);
            checked.notes.push(format!(
                "The delivery was not recorded: the record of deliveries cannot be read or written ({e})."
            ));
            return Ok(checked);
        }
    };
    let name = full_name(given, folder, &book, &repository)?;
    let ask = Ask {
        delivers: &name,
        previous,
        beside,
    };
    let workers = |id: &str| workers_of(id, caller.threads, caller.owner, &book);
    let pass = decide(&book, &ask, &workers, issue, caller.now_ms)?;
    checked.events = pass.events;
    checked.lines = pass.lines;
    checked.notes = pass.notes;
    checked.delivers = Some(name);
    Ok(checked)
}

/// The lines of a request whose words on deliveries do not count: the user is still shown them.
fn not_used(arguments: &Value) -> Vec<Value> {
    let delivers = text(arguments, "delivers").unwrap_or("");
    let said = [text(arguments, "previous"), text(arguments, "beside")];
    let lines = said.into_iter().flatten().flat_map(str::lines).map(str::trim);
    lines
        .filter(|line| !line.is_empty())
        .map(|line| decide::unused(delivers, line))
        .collect()
}

const NEEDED: &str = "Give delivers: the delivery this work is part of (a stage, a bug fix or a release), as \
                      owner/repo#number, #number, or a short release name where there is no GitHub repository.";

/// Checks a request_worker call of the thread `me`.
pub(crate) fn worker(
    tasks: &Tasks,
    threads: &[Value],
    me: &Value,
    arguments: &Value,
    now_ms: i64,
) -> Result<Checked, String> {
    let profile = tasks.dir.parent().unwrap_or(&tasks.dir);
    let caller = Caller {
        profile,
        owner: &tasks.session_id,
        threads,
        now_ms,
    };
    // A reviewer's workers help its review; one the user moved to the top level is a manager.
    if field(me, "role") == "reviewer" && !is_manager(me) {
        return Ok(Checked {
            lines: not_used(arguments),
            ..Checked::default()
        });
    }
    let given = text(arguments, "delivers").ok_or(NEEDED)?;
    opening(&caller, me, arguments, given, &mut look)
}

/// The check of a thread to be opened.
fn opening(
    caller: &Caller<'_>,
    me: &Value,
    arguments: &Value,
    given: &str,
    issue: ReadIssue<'_>,
) -> Result<Checked, String> {
    let folder = text(arguments, "folder").unwrap_or(field(me, "folder"));
    let (book, warning) = settled_book(caller.profile, caller.owner)?;
    warned(check(caller, book, arguments, given, folder, issue), warning)
}

fn refused(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
}

/// Runs the tool with the checked request.
fn go_on(checked: &Checked, post: Post<'_>, run: impl FnOnce(Post<'_>) -> Value) -> Value {
    let mut result = run(&mut |body| checked.send(body, post));
    if result["isError"] != true {
        if let Some(Value::String(answer)) = result.pointer_mut("/content/0/text") {
            answer.push_str(&checked.notes());
        }
    }
    result
}

/// An open_thread call: `open` opens the thread.
pub(crate) fn open_thread(
    tasks: Option<&Tasks>,
    arguments: &Value,
    post: Post<'_>,
    open: impl FnOnce(Post<'_>) -> Value,
) -> Value {
    let (Some(tasks), Some(reason @ ("owner" | "service" | "reviewer"))) = (tasks, text(arguments, "reason")) else {
        return open(post);
    };
    if reason == "reviewer" {
        return if FIELDS.iter().any(|name| text(arguments, name).is_some()) {
            refused("A reviewer hands over no implementation: leave delivers, previous and beside out.")
        } else {
            open(post)
        };
    }
    let given = match text(arguments, "delivers") {
        Some(given) => given,
        None if reason == "service" => return refused(NEEDED),
        None if FIELDS.iter().any(|name| text(arguments, name).is_some()) => {
            return refused("previous and beside go with delivers, the delivery this thread is for.")
        }
        None => return open(post),
    };
    let profile = tasks.dir.parent().unwrap_or(&tasks.dir);
    let threads = read_threads(profile).unwrap_or_default();
    let me = threads.iter().find(|thread| field(thread, "id") == tasks.session_id);
    let caller = Caller {
        profile,
        owner: &tasks.session_id,
        threads: &threads,
        now_ms: now_ms(),
    };
    match opening(&caller, me.unwrap_or(&Value::Null), arguments, given, &mut look) {
        Ok(checked) => go_on(&checked, post, open),
        Err(text) => refused(&text),
    }
}

/// A message to a worker while the record cannot be used: it goes on, and the answer says so.
fn unchecked(book: &std::io::Result<Book>) -> Checked {
    let why = book.as_ref().err().map(ToString::to_string).unwrap_or_default();
    Checked {
        notes: vec![format!(
            "The worker's delivery was not checked: the record of deliveries cannot be read or written ({why})."
        )],
        ..Checked::default()
    }
}

/// The threads a message to `name` reaches, as the shell picks them (ThreadNames.Find, SidebarDrop.Own, WakeThreadAsync).
fn reached<'a>(threads: &'a [Value], owner: &str, arguments: &Value) -> Vec<&'a Value> {
    let wanted = text(arguments, "name").unwrap_or("").to_lowercase();
    let provider = text(arguments, "provider");
    let is = |thread: &Value, part: &str, whole: bool| {
        ["id", "conversationId"].iter().any(|id| {
            let id = field(thread, id).to_lowercase();
            if whole {
                id == part
            } else {
                id.starts_with(part)
            }
        })
    };
    let others = || threads.iter().filter(move |thread| field(thread, "id") != owner);
    // A thread's own name wins over the folder's that one without a name is shown by (`named` false).
    let called = |name: &str| -> Vec<&'a Value> {
        let shown = others().filter(|thread| field(thread, "name").trim().to_lowercase() == name);
        let (own, folder): (Vec<_>, Vec<_>) = shown.partition(|thread| thread["named"] != false);
        if own.is_empty() {
            folder
        } else {
            own
        }
    };
    let mut found: Vec<&Value> = others().filter(|thread| is(thread, &wanted, true)).collect();
    // "name [0e0e25]"
    if let (true, Some((name, id))) = (
        found.is_empty(),
        wanted.strip_suffix(']').and_then(|text| text.rsplit_once('[')),
    ) {
        if id.len() >= 4 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
            found = called(name.trim());
            found.retain(|thread| is(thread, id, false));
        }
    }
    if found.is_empty() {
        found = called(&wanted);
    }
    found.retain(|thread| provider.is_none_or(|provider| field(thread, "provider") == provider));
    let parent = |thread: &Value| {
        let parent = thread.get("parent").unwrap_or(&thread["openedBy"]);
        parent.as_str().unwrap_or("").to_owned()
    };
    let above = threads.iter().find(|thread| field(thread, "id") == owner).map(parent);
    let own = |thread: &&Value| parent(thread) == owner || above.as_deref() == Some(field(thread, "id"));
    if found.len() > 1 && found.iter().any(own) {
        found.retain(own);
    }
    let runs = |thread: &&Value| field(thread, "status") != "ended";
    if found.len() > 1 && found.iter().any(runs) {
        found.retain(runs);
    }
    found
}

/// A message_thread or wake_thread call: `send` sends the message.
pub(crate) fn message(
    tasks: Option<&Tasks>,
    arguments: &Value,
    post: Post<'_>,
    send: impl FnOnce(Post<'_>) -> Value,
) -> Value {
    let Some(tasks) = tasks else {
        return send(post);
    };
    match check_message(tasks, arguments, now_ms(), &mut look) {
        Ok(checked) => go_on(&checked, post, send),
        Err(text) => refused(&text),
    }
}

/// Whether the message says something of deliveries.
fn says(arguments: &Value) -> bool {
    FIELDS.iter().any(|name| text(arguments, name).is_some())
}

/// A message that no delivery is looked at for: it passes, and what it says of them is not used.
fn as_before(arguments: &Value, why: &str) -> Result<Checked, String> {
    let note = format!("delivers, previous and beside were not used: {why}.");
    Ok(Checked {
        notes: if says(arguments) { vec![note] } else { Vec::new() },
        lines: not_used(arguments),
        ..Checked::default()
    })
}

const FROM_BEFORE: &str = "this worker was opened before there were deliveries";

fn check_message(tasks: &Tasks, arguments: &Value, now_ms: i64, issue: ReadIssue<'_>) -> Result<Checked, String> {
    let profile = tasks.dir.parent().unwrap_or(&tasks.dir);
    let owner = tasks.session_id.as_str();
    if arguments["expect_report"] == false {
        return as_before(arguments, "a message that needs no answer hands no work out");
    }
    let Ok(threads) = read_threads(profile) else {
        return as_before(arguments, "Reframe's thread list could not be read");
    };
    let mut workers = reached(&threads, owner, arguments);
    workers.retain(|thread| field(thread, "role") == "worker" && mine(&threads, owner).any(|own| own == *thread));
    if workers.is_empty() {
        return as_before(arguments, "they are for a message to your own worker");
    }
    // One opened before there were deliveries has none, and works on. No change on its way gives it one (it is left out
    // below), so a message to only such ones waits for nothing.
    let empty = Book::default();
    let now = Book::open(profile, owner);
    let known = now.as_ref().unwrap_or(&empty);
    if workers.iter().all(|thread| delivery_of(thread, known).is_none()) {
        return as_before(arguments, FROM_BEFORE);
    }
    let (book, warning) = settled_book(profile, owner).map_err(|text| format!("Not sent. {text}"))?;
    let caller = Caller {
        profile,
        owner,
        threads: &threads,
        now_ms,
    };
    warned(for_workers(&caller, workers, book, arguments, issue), warning)
}

/// The check of a message to these workers of the caller.
fn for_workers(
    caller: &Caller<'_>,
    workers: Vec<&Value>,
    book: std::io::Result<Book>,
    arguments: &Value,
    issue: ReadIssue<'_>,
) -> Result<Checked, String> {
    let empty = Book::default();
    let known = book.as_ref().unwrap_or(&empty);
    let workers: Vec<(&Value, String)> = workers
        .into_iter()
        .filter_map(|thread| Some((thread, delivery_of(thread, known)?.to_owned())))
        .collect();
    let Some((first, _)) = workers.first() else {
        return as_before(arguments, FROM_BEFORE);
    };
    let folder = field(first, "folder");
    let delivers = match text(arguments, "delivers") {
        Some(delivers) => delivers.to_owned(),
        None => {
            let ended = |(thread, name): &(&Value, String)| {
                let how = known.ended.get(&key(name))?;
                Some(format!(
                    "Not sent: \"{}\" was opened for {name}, which has ended ({how}). For new work give delivers, the \
                     delivery it is for now. A closing word goes with expect_report: false.",
                    field(thread, "name")
                ))
            };
            if let Some(text) = workers.iter().find_map(ended) {
                return Err(text);
            }
            let waits = |(_, name): &&(&Value, String)| !known.repairs_before(&key(name)).is_empty();
            match workers.iter().find(waits) {
                Some((_, name)) => name.clone(),
                None if says(arguments) => workers[0].1.clone(),
                None if book.is_err() => return Ok(unchecked(&book)),
                None => return Ok(Checked::default()),
            }
        }
    };
    let before: Vec<(String, String)> = workers
        .iter()
        .map(|(thread, name)| (field(thread, "id").into(), key(name)))
        .collect();
    let readable = book.is_ok();
    let mut checked = check(caller, book, arguments, &delivers, folder, issue)
        .map_err(|text| format!("Not sent. {text}\nA closing word goes with expect_report: false."))?;
    let name = checked.delivers.clone().unwrap_or_default();
    if readable {
        let moved = before.iter().filter(|(_, before)| *before != key(&name));
        let moved = moved.map(|(id, _)| json!({ "event": "worker", "delivery": name, "id": id }));
        checked.events.extend(moved);
    }
    Ok(checked)
}

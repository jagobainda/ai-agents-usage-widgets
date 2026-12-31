use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufRead, BufReader, PipeWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use serde_json::{Number, Value, json};

use crate::config::{CLIENT_NAME, REQUEST_RETRIES, REQUEST_TIMEOUT, RETRY_BACKOFF, WIDGET_CONFIG};
use crate::process::find_codex;
use crate::value_text::display_value;
use widget_common::process::{HiddenProcess, wait};
use widget_common::utils::{home_dir, truthy};

const NOTIFICATION_CAPACITY: usize = 32;

const NOT_RUNNING: AppServerError = AppServerError::Transport("Codex App Server is not running");
const LOST_CONNECTION: AppServerError =
    AppServerError::Transport("Codex App Server connection was lost");
const EXITED: AppServerError = AppServerError::Transport("Codex App Server exited unexpectedly");
const STOPPED: AppServerError = AppServerError::Transport("Codex App Server stopped");
const START_FAILED: AppServerError = AppServerError::Transport("Could not start Codex App Server");

#[derive(Clone, Debug, PartialEq)]
pub enum AppServerError {
    NotFound,
    Transport(&'static str),
    Timeout(&'static str),
    Closed,
    Rpc {
        code: Option<Number>,
        unsupported: bool,
        sign_in: bool,
    },
}

impl fmt::Display for AppServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => formatter.write_str("Codex CLI was not found in PATH"),
            Self::Transport(message) => formatter.write_str(message),
            Self::Timeout(method) => write!(
                formatter,
                "Timed out waiting for App Server method {method}"
            ),
            Self::Closed => formatter.write_str("App Server client is closed"),
            Self::Rpc {
                code: Some(code), ..
            } => write!(formatter, "App Server error {code}"),
            Self::Rpc { code: None, .. } => formatter.write_str("App Server error None"),
        }
    }
}

impl std::error::Error for AppServerError {}

type Response = Result<Value, AppServerError>;
type SharedRouter = Arc<Mutex<MessageRouter>>;

struct MessageRouter {
    pending: HashMap<u64, Sender<Response>>,
    notifications: SyncSender<Value>,
    failure: Option<AppServerError>,
}

impl MessageRouter {
    fn new(notifications: SyncSender<Value>) -> Self {
        Self {
            pending: HashMap::new(),
            notifications,
            failure: None,
        }
    }

    fn register(&mut self, id: u64) -> Receiver<Response> {
        let (send, receive) = mpsc::channel();
        if let Some(failure) = &self.failure {
            let _ = send.send(Err(failure.clone()));
        } else {
            self.pending.insert(id, send);
        }
        receive
    }

    fn dispatch(&mut self, message: Value) {
        if let Some(id) = message.get("id") {
            if let Some(id) = response_id(id)
                && let Some(queue) = self.pending.remove(&id)
            {
                let _ = queue.send(Ok(message));
            }
        } else if message.get("method").and_then(Value::as_str).is_some() {
            let _ = self.notifications.try_send(message);
        }
    }

    fn fail_all(&mut self, error: AppServerError) {
        for (_, queue) in self.pending.drain() {
            let _ = queue.send(Err(error.clone()));
        }
        self.failure = Some(error);
    }
}

fn response_id(value: &Value) -> Option<u64> {
    match value {
        Value::Bool(value) => Some(u64::from(*value)),
        Value::Number(number) => number.as_u64().or_else(|| {
            let number = number.as_f64()?;
            (number >= 0.0 && number.fract() == 0.0 && number < u64::MAX as f64)
                .then_some(number as u64)
        }),
        _ => None,
    }
}

fn read_messages(mut stream: impl BufRead, router: &Mutex<MessageRouter>) {
    let mut line = Vec::new();
    loop {
        match stream.fill_buf() {
            Ok([]) => {
                dispatch_line(&line, router);
                break;
            }
            Ok(bytes) => {
                if let Some(end) = bytes.iter().position(|byte| matches!(byte, b'\r' | b'\n')) {
                    line.extend_from_slice(&bytes[..end]);
                    dispatch_line(&line, router);
                    line.clear();
                    stream.consume(end + 1);
                } else {
                    line.extend_from_slice(bytes);
                    let consumed = bytes.len();
                    stream.consume(consumed);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    router.lock().unwrap().fail_all(EXITED);
}

fn dispatch_line(line: &[u8], router: &Mutex<MessageRouter>) {
    if let Ok(message) = serde_json::from_str(String::from_utf8_lossy(line).trim()) {
        router.lock().unwrap().dispatch(message);
    }
}

#[derive(Serialize)]
struct Request<'a> {
    method: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<&'a Value>,
}

fn write_message(mut stream: impl Write, request: &Request<'_>) -> Result<(), AppServerError> {
    let mut line = serde_json::to_vec(request).map_err(|_| LOST_CONNECTION)?;
    line.extend(b"\r\n");
    stream
        .write_all(&line)
        .and_then(|()| stream.flush())
        .map_err(|_| LOST_CONNECTION)
}

fn spawn_reader(name: &str, task: Box<dyn FnOnce() + Send>) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().name(name.into()).spawn(task)
}

fn shutdown_server(
    process: HiddenProcess,
    stdin: PipeWriter,
    router: &SharedRouter,
    readers: impl IntoIterator<Item = JoinHandle<()>>,
) {
    router.lock().unwrap().fail_all(STOPPED);
    drop(stdin);
    let _ = process.wait(Duration::from_millis(500));
    process.terminate_tree();
    let _ = process.wait(Duration::from_secs(2));
    for reader in readers {
        if wait(&reader, Duration::from_millis(500)).unwrap_or(false) {
            let _ = reader.join();
        }
    }
}

struct Server {
    process: HiddenProcess,
    stdin: PipeWriter,
    router: SharedRouter,
    readers: [JoinHandle<()>; 2],
}

impl Server {
    fn spawn(path: PathBuf, notifications: SyncSender<Value>) -> Result<Self, AppServerError> {
        Self::spawn_with(path, notifications, spawn_reader)
    }

    fn spawn_with<F>(
        path: PathBuf,
        notifications: SyncSender<Value>,
        mut spawn_thread: F,
    ) -> Result<Self, AppServerError>
    where
        F: FnMut(&str, Box<dyn FnOnce() + Send>) -> io::Result<JoinHandle<()>>,
    {
        let (child_stdin, stdin) = io::pipe().map_err(|_| START_FAILED)?;
        let (process, stdout, mut stderr) =
            HiddenProcess::spawn(&path, &["app-server"], child_stdin, None).map_err(|error| {
                match error.kind() {
                    io::ErrorKind::NotFound => AppServerError::NotFound,
                    _ => START_FAILED,
                }
            })?;
        let router = Arc::new(Mutex::new(MessageRouter::new(notifications)));
        let stdout_router = Arc::clone(&router);
        let stdout_reader = match spawn_thread(
            "codex-app-server-stdout",
            Box::new(move || {
                read_messages(BufReader::new(stdout), &stdout_router);
            }),
        ) {
            Ok(reader) => reader,
            Err(_) => {
                shutdown_server(process, stdin, &router, []);
                return Err(START_FAILED);
            }
        };
        let stderr_reader = match spawn_thread(
            "codex-app-server-stderr",
            Box::new(move || {
                let _ = io::copy(&mut stderr, &mut io::sink());
            }),
        ) {
            Ok(reader) => reader,
            Err(_) => {
                shutdown_server(process, stdin, &router, [stdout_reader]);
                return Err(START_FAILED);
            }
        };
        Ok(Self {
            process,
            stdin,
            router,
            readers: [stdout_reader, stderr_reader],
        })
    }

    fn send(&mut self, request: &Request<'_>) -> Result<(), AppServerError> {
        if !self.process.is_running() {
            return Err(NOT_RUNNING);
        }
        write_message(&mut self.stdin, request)
    }

    fn begin_request(
        &mut self,
        id: u64,
        method: &'static str,
        params: Option<&Value>,
    ) -> Result<Receiver<Response>, AppServerError> {
        let response = self.router.lock().unwrap().register(id);
        if let Err(error) = self.send(&Request {
            method,
            id: Some(id),
            params,
        }) {
            self.router.lock().unwrap().pending.remove(&id);
            return Err(error);
        }
        Ok(response)
    }

    fn stop(self) {
        shutdown_server(self.process, self.stdin, &self.router, self.readers);
    }
}

fn wait_for_result(
    response: Receiver<Response>,
    router: &SharedRouter,
    id: u64,
    method: &'static str,
    timeout: Duration,
) -> Response {
    let message = match response.recv_timeout(timeout) {
        Ok(message) => message?,
        Err(RecvTimeoutError::Timeout) => {
            router.lock().unwrap().pending.remove(&id);
            return Err(AppServerError::Timeout(method));
        }
        Err(RecvTimeoutError::Disconnected) => return Err(EXITED),
    };
    if let Some(error) = message
        .get("error")
        .filter(|error| error.as_object().is_some())
    {
        return Err(rpc_error(error));
    }
    let Value::Object(mut fields) = message else {
        unreachable!("the router only delivers objects");
    };
    fields
        .shift_remove("result")
        .ok_or(AppServerError::Transport(
            "App Server returned an invalid response",
        ))
}

fn rpc_error(error: &Value) -> AppServerError {
    let code = match error.get("code") {
        Some(Value::Number(code)) => Some(code.clone()),
        _ => None,
    };
    let message = error
        .get("message")
        .filter(|message| truthy(message))
        .map_or_else(String::new, |message| display_value(message).to_lowercase());
    let unsupported = code.as_ref().and_then(Number::as_f64) == Some(-32601.0)
        || message.contains("method not found");
    let sign_in = [
        "unauthorized",
        "not logged",
        "login",
        "sign in",
        "auth",
        "credential",
    ]
    .into_iter()
    .any(|term| message.contains(term));
    AppServerError::Rpc {
        code,
        unsupported,
        sign_in,
    }
}

#[derive(Default)]
struct State {
    server: Option<Server>,
    auth_modified: Option<SystemTime>,
    closed: bool,
}

pub struct CodexAppServerClient {
    state: Mutex<State>,
    next_id: AtomicU64,
    timeout: Duration,
    retries: u32,
    backoff: Duration,
    resolve: Box<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    sleep: Box<dyn Fn(Duration) + Send + Sync>,
    auth_path: PathBuf,
    notifications: SyncSender<Value>,
    _notification_receiver: Mutex<Receiver<Value>>,
}

impl CodexAppServerClient {
    pub fn new() -> Self {
        Self::with_options(
            REQUEST_TIMEOUT,
            REQUEST_RETRIES,
            RETRY_BACKOFF,
            find_codex,
            thread::sleep,
            std::env::var_os("CODEX_HOME")
                .filter(|path| !path.is_empty())
                .map_or_else(|| home_dir().join(".codex"), PathBuf::from)
                .join("auth.json"),
        )
    }

    fn with_options(
        timeout: Duration,
        retries: u32,
        backoff: Duration,
        resolve: impl Fn() -> Option<PathBuf> + Send + Sync + 'static,
        sleep: impl Fn(Duration) + Send + Sync + 'static,
        auth_path: PathBuf,
    ) -> Self {
        let (notifications, receive) = mpsc::sync_channel(NOTIFICATION_CAPACITY);
        Self {
            state: Mutex::new(State::default()),
            next_id: AtomicU64::new(1),
            timeout,
            retries,
            backoff,
            resolve: Box::new(resolve),
            sleep: Box::new(sleep),
            auth_path,
            notifications,
            _notification_receiver: Mutex::new(receive),
        }
    }

    fn stop_server(&self, take: impl FnOnce(&mut State) -> bool) {
        let retired = {
            let mut state = self.state.lock().unwrap();
            take(&mut state).then(|| state.server.take()).flatten()
        };
        if let Some(server) = retired {
            server.stop();
        }
    }

    fn start(&self) -> Result<MutexGuard<'_, State>, AppServerError> {
        loop {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return Err(AppServerError::Closed);
            }
            let auth_modified = self
                .auth_path
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok();
            if state.auth_modified == auth_modified
                && state
                    .server
                    .as_ref()
                    .is_some_and(|server| server.process.is_running())
            {
                return Ok(state);
            }
            if let Some(server) = state.server.take() {
                drop(state);
                server.stop();
                continue;
            }
            let executable = (self.resolve)().ok_or(AppServerError::NotFound)?;
            let mut server = Server::spawn(executable, self.notifications.clone())?;
            if let Err(error) = self.initialize(&mut server) {
                drop(state);
                server.stop();
                return Err(error);
            }
            state.server = Some(server);
            state.auth_modified = auth_modified;
            return Ok(state);
        }
    }

    fn initialize(&self, server: &mut Server) -> Result<(), AppServerError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let method = "initialize";
        let init_params = json!({
            "clientInfo": {
                "name": CLIENT_NAME,
                "title": WIDGET_CONFIG.display_name,
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {},
        });
        let response = server.begin_request(id, method, Some(&init_params))?;
        wait_for_result(response, &server.router, id, method, self.timeout)?;
        let initialized_params = json!({});
        server.send(&Request {
            method: "initialized",
            id: None,
            params: Some(&initialized_params),
        })
    }

    pub fn request(
        &self,
        method: &'static str,
        params: Option<Value>,
        retries: Option<u32>,
        restarted: &mut bool,
    ) -> Response {
        let retries = retries.unwrap_or(self.retries);
        let mut attempt = 0;
        let mut stale_retry = false;
        loop {
            let mut origin = None;
            let error = match self.request_once(method, params.as_ref(), &mut origin) {
                Ok(result) => return Ok(result),
                Err(error) => error,
            };
            let stale = matches!(
                error,
                AppServerError::Rpc { sign_in: true, .. }
                    | AppServerError::Rpc {
                        unsupported: true,
                        ..
                    }
            );
            let disconnected = matches!(
                error,
                AppServerError::Timeout(_) | AppServerError::Transport(_)
            );
            if (stale || disconnected)
                && let Some(origin) = origin
            {
                self.stop_server(|state| {
                    state
                        .server
                        .as_ref()
                        .is_some_and(|server| Arc::ptr_eq(&server.router, &origin))
                });
            }
            if stale && !*restarted {
                *restarted = true;
                stale_retry = true;
                continue;
            }
            if stale_retry || !disconnected || attempt == retries {
                return Err(error);
            }
            (self.sleep)(self.backoff.saturating_mul(2_u32.saturating_pow(attempt)));
            attempt += 1;
        }
    }

    fn request_once(
        &self,
        method: &'static str,
        params: Option<&Value>,
        origin: &mut Option<SharedRouter>,
    ) -> Response {
        let mut state = self.start()?;
        let server = state.server.as_mut().ok_or(NOT_RUNNING)?;
        let router = Arc::clone(&server.router);
        *origin = Some(Arc::clone(&router));
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let response = server.begin_request(id, method, params)?;
        drop(state);
        wait_for_result(response, &router, id, method, self.timeout)
    }

    pub fn close(&self) {
        self.stop_server(|state| {
            state.closed = true;
            true
        });
    }
}

impl Drop for CodexAppServerClient {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Cursor;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::path::Path;
    use tempfile::TempDir;
    use widget_common::UsageProvider;
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

    use crate::provider::CodexProvider;

    const NOTICE: &str = "account/rateLimits/updated";

    fn message(raw: &str) -> Value {
        serde_json::from_str(raw).unwrap()
    }

    #[test]
    fn correlates_out_of_order_responses_by_id() {
        let (notifications, _) = mpsc::sync_channel(NOTIFICATION_CAPACITY);
        let mut router = MessageRouter::new(notifications);
        let first = router.register(1);
        let second = router.register(2);
        router.dispatch(message(r#"{"id":2,"result":"second"}"#));
        router.dispatch(message(r#"{"id":1,"result":"first"}"#));
        let first = first.try_recv().unwrap().unwrap();
        let second = second.try_recv().unwrap().unwrap();
        assert_eq!(first.get("result").and_then(Value::as_str), Some("first"));
        assert_eq!(second.get("result").and_then(Value::as_str), Some("second"));
    }

    #[test]
    fn keeps_interleaved_notification() {
        let (notifications, receive) = mpsc::sync_channel(NOTIFICATION_CAPACITY);
        let router = Mutex::new(MessageRouter::new(notifications));
        let response = router.lock().unwrap().register(9);
        let input = b"\r\ninvalid JSON\r\n{\"method\":\"account/rateLimits/updated\",\"params\":{}}\r{\"id\":9,\"result\":{\"ok\":true}}";
        read_messages(Cursor::new(input), &router);
        let notice = receive.try_recv().unwrap();
        assert_eq!(notice.get("method").and_then(Value::as_str), Some(NOTICE));
        assert!(
            notice
                .get("params")
                .unwrap()
                .as_object()
                .unwrap()
                .is_empty()
        );
        let response = response.try_recv().unwrap().unwrap();
        assert!(
            response
                .get("result")
                .unwrap()
                .get("ok")
                .unwrap()
                .as_bool()
                .unwrap()
        );
    }

    #[test]
    fn full_notification_queue_does_not_block_responses() {
        let (notifications, receive) = mpsc::sync_channel(NOTIFICATION_CAPACITY);
        let mut router = MessageRouter::new(notifications);
        let response = router.register(1);
        for _ in 0..=NOTIFICATION_CAPACITY {
            router.dispatch(json!({"method": NOTICE}));
        }
        router.dispatch(json!({"id": 1, "result": "ok"}));
        assert_eq!(response.try_recv().unwrap().unwrap()["result"], "ok");
        assert_eq!(receive.try_iter().count(), NOTIFICATION_CAPACITY);
    }

    #[test]
    fn read_messages_distinguishes_eof_from_read_error() {
        struct ScriptedBufRead {
            steps: std::collections::VecDeque<io::Result<Vec<u8>>>,
            current: Vec<u8>,
            offset: usize,
        }

        impl io::Read for ScriptedBufRead {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                unreachable!()
            }
        }

        impl BufRead for ScriptedBufRead {
            fn fill_buf(&mut self) -> io::Result<&[u8]> {
                if self.offset < self.current.len() {
                    return Ok(&self.current[self.offset..]);
                }
                match self.steps.pop_front() {
                    Some(Ok(bytes)) => {
                        self.current = bytes;
                        self.offset = 0;
                        Ok(&self.current)
                    }
                    Some(Err(err)) => Err(err),
                    None => Ok(&[]),
                }
            }

            fn consume(&mut self, amt: usize) {
                self.offset += amt;
            }
        }

        let (notifications, _) = mpsc::sync_channel(NOTIFICATION_CAPACITY);
        let eof_router = Mutex::new(MessageRouter::new(notifications));
        let eof_pending = eof_router.lock().unwrap().register(2);
        let eof_response = eof_router.lock().unwrap().register(1);
        read_messages(Cursor::new(br#"{"id":1,"result":"eof"}"#), &eof_router);
        assert_eq!(eof_response.try_recv().unwrap().unwrap()["result"], "eof");
        assert_eq!(eof_pending.try_recv().unwrap(), Err(EXITED));

        let (notifications, _) = mpsc::sync_channel(NOTIFICATION_CAPACITY);
        let err_router = Mutex::new(MessageRouter::new(notifications));
        let ok_response = err_router.lock().unwrap().register(1);
        let partial_response = err_router.lock().unwrap().register(2);
        let stream = ScriptedBufRead {
            steps: std::collections::VecDeque::from([
                Err(io::Error::from(io::ErrorKind::Interrupted)),
                Ok(b"{\"id\":1,\"result\":\"ok\"}\n{\"id\":2,\"result\":\"partial\"}".to_vec()),
                Err(io::Error::other("pipe failed")),
            ]),
            current: Vec::new(),
            offset: 0,
        };
        read_messages(stream, &err_router);
        assert_eq!(ok_response.try_recv().unwrap().unwrap()["result"], "ok");
        assert_eq!(partial_response.try_recv().unwrap(), Err(EXITED));
    }

    #[test]
    fn second_reader_spawn_failure_cleans_up_process_and_first_reader() {
        use std::sync::atomic::AtomicBool;

        let fake = FakeServer::new("normal");
        let (notifications, _) = mpsc::sync_channel(NOTIFICATION_CAPACITY);
        let first_reader_finished = Arc::new(AtomicBool::new(false));
        let first_done = Arc::clone(&first_reader_finished);
        let mut spawns = 0;

        let result = Server::spawn_with(fake.launcher(), notifications, |name, task| {
            spawns += 1;
            if spawns == 1 {
                let done = Arc::clone(&first_done);
                spawn_reader(
                    name,
                    Box::new(move || {
                        task();
                        done.store(true, Ordering::SeqCst);
                    }),
                )
            } else {
                Err(io::Error::other("stderr reader spawn failed"))
            }
        });

        assert!(matches!(result, Err(START_FAILED)));
        assert_eq!(spawns, 2);
        assert!(first_reader_finished.load(Ordering::SeqCst));
        assert_eq!(fs::read_to_string(fake.marker()).unwrap(), "stdin closed");
    }

    #[test]
    fn missing_codex_executable_is_reported() {
        let client = CodexAppServerClient::with_options(
            Duration::from_millis(100),
            0,
            Duration::ZERO,
            || None,
            thread::sleep,
            tempfile::tempdir().unwrap().path().join("auth.json"),
        );
        assert!(matches!(
            client.request("account/rateLimits/read", None, None, &mut false),
            Err(AppServerError::NotFound)
        ));
        client.close();
    }

    #[test]
    fn notification_can_arrive_before_response() {
        let fake = FakeServer::new("interleave");
        let client = fake.client(Duration::from_secs(1), 0, Duration::ZERO, thread::sleep);
        let response = client.request("test/read", None, None, &mut false).unwrap();
        assert!(response.get("ok").unwrap().as_bool().unwrap());
        let notification = client
            ._notification_receiver
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        assert_eq!(
            notification.get("method").and_then(Value::as_str),
            Some(NOTICE)
        );
        client.close();
    }

    #[test]
    fn request_timeout_stops_process() {
        let fake = FakeServer::new("hang");
        let client = fake.client(Duration::from_millis(200), 0, Duration::ZERO, thread::sleep);
        assert!(matches!(
            client.request("test/hang", None, None, &mut false),
            Err(AppServerError::Timeout("test/hang"))
        ));
        assert!(client.state.lock().unwrap().server.is_none());
        let pid = fs::read_to_string(fake.marker())
            .unwrap()
            .parse::<u32>()
            .unwrap();
        assert_process_exited(pid);
        client.close();
    }

    fn assert_process_exited(pid: u32) {
        // SAFETY: OpenProcess takes value arguments only; a null return is checked below before wrapping.
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            assert_eq!(
                io::Error::last_os_error().raw_os_error(),
                Some(ERROR_INVALID_PARAMETER as i32)
            );
        } else {
            // SAFETY: OpenProcess returned a non-null, newly opened handle with exclusive ownership.
            let process = unsafe { OwnedHandle::from_raw_handle(process) };
            assert!(wait(&process, Duration::from_secs(1)).unwrap());
        }
    }

    #[test]
    fn dead_process_is_restarted_with_backoff() {
        let fake = FakeServer::new("restart");
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let recorded_sleeps = Arc::clone(&sleeps);
        let client = fake.client(
            Duration::from_secs(1),
            1,
            Duration::from_millis(10),
            move |delay| {
                recorded_sleeps.lock().unwrap().push(delay);
            },
        );
        let response = client
            .request("test/restart", None, None, &mut false)
            .unwrap();
        assert!(response.get("restarted").unwrap().as_bool().unwrap());
        assert_eq!(
            fs::read_to_string(fake.marker()).unwrap(),
            "first process exited"
        );
        assert_eq!(*sleeps.lock().unwrap(), [Duration::from_millis(10)]);
        client.close();
    }

    #[test]
    fn close_terminates_subprocess() {
        let fake = FakeServer::new("normal");
        let client = fake.client(Duration::from_secs(1), 0, Duration::ZERO, thread::sleep);
        let process = {
            let state = client.start().unwrap();
            let process = &state.server.as_ref().unwrap().process;
            assert!(process.is_running());
            std::os::windows::io::AsHandle::as_handle(process)
                .try_clone_to_owned()
                .unwrap()
        };
        client.close();
        assert!(client.state.lock().unwrap().server.is_none());
        assert!(wait(&process, Duration::ZERO).unwrap());
        assert_eq!(fs::read_to_string(fake.marker()).unwrap(), "stdin closed");
        client.close();
    }

    #[test]
    fn close_does_not_wait_on_state_lock_while_retired_server_stops() {
        let fake = FakeServer::new("normal");
        let client =
            Arc::new(fake.client(Duration::from_secs(1), 0, Duration::ZERO, thread::sleep));
        let router = {
            let state = client.start().unwrap();
            Arc::clone(&state.server.as_ref().unwrap().router)
        };

        let router_guard = router.lock().unwrap();
        let (retiring_tx, retiring_rx) = mpsc::channel();
        let (retired_tx, retired_rx) = mpsc::channel();
        let worker_client = Arc::clone(&client);
        let worker_router = Arc::clone(&router);
        let handle = thread::spawn(move || {
            worker_client.stop_server(|state| {
                let matches = state
                    .server
                    .as_ref()
                    .is_some_and(|server| Arc::ptr_eq(&server.router, &worker_router));
                let _ = retiring_tx.send(());
                matches
            });
            let _ = retired_tx.send(());
        });

        retiring_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let (closed_tx, closed_rx) = mpsc::channel();
        let closer_client = Arc::clone(&client);
        let closer = thread::spawn(move || {
            closer_client.close();
            let _ = closed_tx.send(());
        });

        closed_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("close blocked while retired server was stopping");
        assert!(retired_rx.try_recv().is_err());

        drop(router_guard);
        closer.join().unwrap();
        handle.join().unwrap();
        assert!(matches!(
            client.request("test/after-close", None, Some(0), &mut false),
            Err(AppServerError::Closed)
        ));
    }

    #[test]
    fn provider_checks_account_without_refreshing_when_no_windows_are_available() {
        for mode in [
            "unsigned",
            "signed",
            "account_rpc",
            "account_rpc_other",
            "account_timeout",
            "account_transport",
        ] {
            let fake = FakeServer::new(mode);
            let provider = CodexProvider::with_client(fake.client(
                Duration::from_secs(3),
                0,
                Duration::ZERO,
                thread::sleep,
            ));
            match mode {
                "unsigned" => assert!(
                    provider
                        .fetch_usage()
                        .unwrap_err()
                        .0
                        .contains("not signed in")
                ),
                "account_timeout" => {
                    assert!(provider.fetch_usage().unwrap_err().0.contains("timed out"))
                }
                "account_transport" => assert!(
                    provider
                        .fetch_usage()
                        .unwrap_err()
                        .0
                        .contains("stopped unexpectedly")
                ),
                _ => {
                    let usage = provider.fetch_usage().unwrap();
                    assert!(usage.limits.is_empty());
                    assert_eq!(usage.details, ["Plan · Plus"]);
                }
            }
            provider.close();
            if mode == "account_rpc" {
                for pid in fake.assert_launches(2) {
                    assert_process_exited(pid);
                }
            }
        }
    }

    #[test]
    fn provider_restarts_stale_servers_once_per_refresh() {
        for (mode, retries) in [
            ("sign_in_once", 0),
            ("unsupported_once", 0),
            ("sign_in_always", REQUEST_RETRIES),
            ("shared_budget", REQUEST_RETRIES),
        ] {
            let fake = FakeServer::new(mode);
            let provider = CodexProvider::with_client(fake.client(
                Duration::from_secs(3),
                retries,
                Duration::ZERO,
                |_| panic!("unexpected transport retry"),
            ));
            let result = provider.fetch_usage();
            if mode.ends_with("_once") {
                assert_eq!(result.unwrap().primary().unwrap().label, "7-day window");
                provider.close();
            } else {
                assert!(result.unwrap_err().0.contains("not signed in"));
            }
            let pids = fake.assert_launches(2);
            for pid in pids {
                assert_process_exited(pid);
            }
        }
    }

    #[test]
    fn replaces_server_when_auth_file_metadata_changes() {
        let fake = FakeServer::new("auth_change");
        let client = fake.client(Duration::from_secs(3), 0, Duration::ZERO, thread::sleep);
        let auth_path = &client.auth_path;
        fs::write(auth_path, "").unwrap();
        let initial_modified = fs::metadata(auth_path).unwrap().modified().unwrap();
        let first = client.request("test/read", None, None, &mut false).unwrap();
        let same = client.request("test/read", None, None, &mut false).unwrap();
        assert_eq!(first, same);
        fs::File::options()
            .write(true)
            .open(auth_path)
            .unwrap()
            .set_modified(initial_modified + Duration::from_secs(2))
            .unwrap();
        let second = client.request("test/read", None, None, &mut false).unwrap();
        assert_ne!(first, second);
        let pids = fake.assert_launches(2);
        assert_process_exited(pids[0]);
        client.close();
        assert_process_exited(pids[1]);
    }

    struct FakeServer {
        directory: TempDir,
    }

    impl FakeServer {
        fn new(mode: &str) -> Self {
            let directory = tempfile::Builder::new()
                .prefix("codex test & %CODEX_WIDGET_TEST_UNSET% ")
                .tempdir()
                .unwrap();
            let fake = Self { directory };
            let exe = std::env::current_exe().unwrap();
            let marker = fake.marker();
            fs::write(fake.launcher(), format!(
                "@echo off\r\nif not \"%~1\"==\"app-server\" exit /b 8\r\nset \"CODEX_WIDGET_TEST_MODE={mode}\"\r\nset \"CODEX_WIDGET_TEST_MARKER={}\"\r\n\"{}\" --exact app_server::tests::fake_server --ignored --nocapture\r\nexit /b %errorlevel%\r\n",
                marker.to_string_lossy().replace('%', "%%"),
                exe.to_string_lossy().replace('%', "%%")
            )).unwrap();
            fake
        }

        fn launcher(&self) -> PathBuf {
            self.directory.path().join("codex.cmd")
        }

        fn marker(&self) -> PathBuf {
            self.directory.path().join("marker")
        }

        fn assert_launches(&self, count: usize) -> Vec<u32> {
            let pids: Vec<_> = fs::read_to_string(self.marker())
                .unwrap()
                .lines()
                .map(|pid| pid.parse().unwrap())
                .collect();
            assert_eq!(pids.len(), count);
            pids
        }

        fn client(
            &self,
            timeout: Duration,
            retries: u32,
            backoff: Duration,
            sleep: impl Fn(Duration) + Send + Sync + 'static,
        ) -> CodexAppServerClient {
            let launcher = self.launcher();
            CodexAppServerClient::with_options(
                timeout,
                retries,
                backoff,
                move || Some(launcher.clone()),
                sleep,
                self.directory.path().join("auth.json"),
            )
        }
    }

    #[test]
    #[ignore = "fixture launched only by the app-server tests"]
    fn fake_server() {
        let mode = std::env::var("CODEX_WIDGET_TEST_MODE").unwrap();
        let marker = std::env::var_os("CODEX_WIDGET_TEST_MARKER").unwrap();
        let marker = Path::new(&marker);
        println!();
        let mut responses = io::stdout().lock();
        let started_before = marker.exists();
        if matches!(
            mode.as_str(),
            "account_rpc"
                | "sign_in_once"
                | "unsupported_once"
                | "sign_in_always"
                | "shared_budget"
                | "auth_change"
        ) {
            let mut launches = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(marker)
                .unwrap();
            writeln!(launches, "{}", std::process::id()).unwrap();
        }
        let mut id = None;
        let mut initialized = false;
        for raw in io::stdin().lock().lines() {
            let request: Value = serde_json::from_str(&raw.unwrap()).unwrap();
            let method = request["method"].as_str().unwrap();
            let request_id = request["id"].as_u64();
            let result = match method {
                "initialize" => {
                    assert!(!initialized);
                    assert_eq!(
                        request["params"],
                        json!({
                            "clientInfo": {
                                "name": "codex_usage_widget",
                                "title": "Codex Usage Widget",
                                "version": env!("CARGO_PKG_VERSION"),
                            },
                            "capabilities": {},
                        })
                    );
                    if mode == "hang" {
                        fs::write(marker, std::process::id().to_string()).unwrap();
                    }
                    if !started_before {
                        assert_eq!(request_id, Some(1));
                    } else if mode == "restart" {
                        assert_eq!(request_id, Some(3));
                    }
                    id = request_id;
                    json!({"userAgent": "test"})
                }
                "initialized" => {
                    assert!(!initialized);
                    assert!(request.get("id").is_none());
                    assert_eq!(request["params"], json!({}));
                    initialized = true;
                    continue;
                }
                _ => {
                    assert!(initialized);
                    assert_eq!(request_id, id.map(|value| value + 1));
                    id = request_id;
                    match mode.as_str() {
                        "interleave" => {
                            writeln!(
                                responses,
                                "{}",
                                json!({"method": NOTICE, "params": {"test": true}})
                            )
                            .unwrap();
                            json!({"ok": true})
                        }
                        "hang" => {
                            thread::sleep(Duration::from_secs(10));
                            continue;
                        }
                        "restart" if !marker.exists() => {
                            fs::write(marker, "first process exited").unwrap();
                            std::process::exit(7);
                        }
                        "restart" => json!({"restarted": true}),
                        "auth_change" => json!({"pid": std::process::id()}),
                        "unsigned" | "signed" | "account_rpc" | "account_rpc_other"
                        | "account_timeout" | "account_transport" | "shared_budget"
                        | "sign_in_once" | "unsupported_once" | "sign_in_always" => {
                            let rate_limits = method == "account/rateLimits/read";
                            if rate_limits {
                                assert!(request.get("params").is_none());
                            } else {
                                assert_eq!(method, "account/read");
                                assert_eq!(request["params"], json!({"refreshToken": false}));
                                if mode == "account_timeout" {
                                    thread::sleep(Duration::from_secs(10));
                                    continue;
                                }
                                if mode == "account_transport" {
                                    std::process::exit(7);
                                }
                            }
                            let error = match mode.as_str() {
                                "sign_in_always" => Some((-32600, "Sign in required")),
                                "shared_budget" if !started_before || !rate_limits => {
                                    Some((-32600, "Sign in required"))
                                }
                                "sign_in_once" if !started_before => {
                                    Some((-32600, "Sign in required"))
                                }
                                "unsupported_once" if !started_before => {
                                    Some((-32601, "Method not found"))
                                }
                                "account_rpc" if !rate_limits => Some((-32601, "Method not found")),
                                "account_rpc_other" if !rate_limits => {
                                    Some((-32600, "Invalid request"))
                                }
                                _ => None,
                            };
                            if let Some((code, message)) = error {
                                writeln!(responses, "{}", json!({
                                    "id": request_id, "error": {"code": code, "message": message}
                                })).unwrap();
                                responses.flush().unwrap();
                                continue;
                            }
                            if rate_limits {
                                match mode.as_str() {
                                    "sign_in_once" | "unsupported_once" => serde_json::from_str(
                                        include_str!("../tests/fixtures/prolite.json"),
                                    )
                                    .unwrap(),
                                    _ => json!({"rateLimits": {"planType": "plus"}}),
                                }
                            } else {
                                let account = if mode == "unsigned" {
                                    Value::Null
                                } else {
                                    json!({})
                                };
                                json!({"requiresOpenaiAuth": true, "account": account})
                            }
                        }
                        _ => json!({}),
                    }
                }
            };
            writeln!(responses, "{}", json!({"id": request_id, "result": result})).unwrap();
            responses.flush().unwrap();
        }
        if mode == "normal" {
            fs::write(marker, "stdin closed").unwrap();
        }
    }
}

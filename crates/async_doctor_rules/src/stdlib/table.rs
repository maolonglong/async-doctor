//! Stdlib sink table with qualname normalization.

use std::borrow::Cow;
use std::sync::OnceLock;

use async_doctor_core::{SinkHit, SinkTable};
use rustc_hash::FxHashMap;

use super::sinks::STDLIB_SINKS;

/// Sink table backed by [`STDLIB_SINKS`], with alias normalization.
#[derive(Debug, Default, Clone)]
pub struct StdlibSinkTable;

impl StdlibSinkTable {
    pub fn new() -> Self {
        Self
    }

    fn normalize(qualname: &str) -> Cow<'_, str> {
        let mut q = Cow::Borrowed(qualname);
        // Apply in order; some need multiple passes (e.g. `_thread.lock.acquire`).
        let replacements = [
            ("_io.", "io."),
            ("_sqlite3.", "sqlite3."),
            ("_socket.socket.", "socket.socket."),
            ("_socket.", "socket."),
            ("posix.", "os."),
            ("nt.", "os."),
            ("_bz2.", "bz2."),
            ("_lzma.", "lzma."),
            ("_ssl._SSLContext.", "ssl.SSLContext."),
            ("_ssl.", "ssl."),
            ("_zoneinfo.", "zoneinfo."),
            ("zoneinfo._zoneinfo.", "zoneinfo."),
            ("_hashlib.", "hashlib."),
            // CPython runtime types behind `threading.Lock()` / `RLock()`.
            ("_thread.lock.", "threading.Lock."),
            ("_thread.RLock.", "threading.RLock."),
            ("_thread.", "threading."),
            ("pathlib._local.Path.", "pathlib.Path."),
            ("pathlib._local.", "pathlib."),
            ("pathlib.PosixPath.", "pathlib.Path."),
            ("pathlib.WindowsPath.", "pathlib.Path."),
            (
                "configparser.ConfigParser.",
                "configparser.RawConfigParser.",
            ),
            (
                "configparser.SafeConfigParser.",
                "configparser.RawConfigParser.",
            ),
            (
                "importlib_metadata.PathDistribution.",
                "importlib.metadata.Distribution.",
            ),
            ("importlib_metadata.", "importlib.metadata."),
            (
                "importlib.metadata.PathDistribution.",
                "importlib.metadata.Distribution.",
            ),
            (
                "importlib_resources.abc.Traversable.",
                "importlib.resources.abc.Traversable.",
            ),
            ("importlib_resources._common.", "importlib.resources."),
            ("importlib_resources._functional.", "importlib.resources."),
            ("importlib_resources.", "importlib.resources."),
            (
                "importlib.resources.simple.SimpleReader.",
                "importlib.resources.abc.Traversable.",
            ),
            (
                "importlib.resources.readers.",
                "importlib.resources.abc.Traversable.",
            ),
            (
                "importlib.abc.Traversable.",
                "importlib.resources.abc.Traversable.",
            ),
            (
                "importlib._abc.Traversable.",
                "importlib.resources.abc.Traversable.",
            ),
            ("importlib.resources._common.", "importlib.resources."),
            ("importlib.resources._functional.", "importlib.resources."),
            ("sqlite3.dbapi2.", "sqlite3."),
            // CPython hides Future behind concurrent.futures._base.
            (
                "concurrent.futures._base.Future.",
                "concurrent.futures.Future.",
            ),
            ("concurrent.futures._base.", "concurrent.futures."),
            (
                "concurrent.futures.thread.ThreadPoolExecutor.",
                "concurrent.futures.ThreadPoolExecutor.",
            ),
            (
                "concurrent.futures.process.ProcessPoolExecutor.",
                "concurrent.futures.ProcessPoolExecutor.",
            ),
            (
                "multiprocessing.context.SpawnProcess.",
                "multiprocessing.process.BaseProcess.",
            ),
            (
                "multiprocessing.context.ForkProcess.",
                "multiprocessing.process.BaseProcess.",
            ),
            (
                "multiprocessing.context.ForkServerProcess.",
                "multiprocessing.process.BaseProcess.",
            ),
            (
                "multiprocessing.context.Process.",
                "multiprocessing.process.BaseProcess.",
            ),
            (
                "multiprocessing.Process.",
                "multiprocessing.process.BaseProcess.",
            ),
            (
                "multiprocessing.connection._ConnectionBase.",
                "multiprocessing.connection.Connection.",
            ),
            (
                "multiprocessing.connection.PipeConnection.",
                "multiprocessing.connection.Connection.",
            ),
            ("multiprocessing.Queue.", "multiprocessing.queues.Queue."),
            (
                "multiprocessing.SimpleQueue.",
                "multiprocessing.queues.SimpleQueue.",
            ),
            (
                "multiprocessing.JoinableQueue.",
                "multiprocessing.queues.JoinableQueue.",
            ),
            ("multiprocessing.Pool.", "multiprocessing.pool.Pool."),
            ("smtplib.SMTP_SSL.", "smtplib.SMTP."),
            ("imaplib.IMAP4_SSL.", "imaplib.IMAP4."),
            ("ftplib.FTP_TLS.", "ftplib.FTP."),
        ];
        for (from, to) in replacements {
            if let Some(rest) = q.strip_prefix(from) {
                q = Cow::Owned(format!("{to}{rest}"));
            }
        }
        if q == "open" {
            return Cow::Borrowed("builtins.open");
        }
        // `_thread.lock` is the runtime type behind `threading.Lock()`.
        if q.contains("_thread.lock.") {
            q = Cow::Owned(q.replace("_thread.lock.", "threading.Lock."));
        }
        // ty may surface `LockType.acquire` / `LockType.release` for
        // `threading.Lock()` instances — map only those methods (not
        // `__enter__`, which would flood short-lock candidates).
        for (from, to) in [
            ("_thread.LockType.acquire", "threading.Lock.acquire"),
            ("_thread.LockType.release", "threading.Lock.release"),
            ("threading.LockType.acquire", "threading.Lock.acquire"),
            ("threading.LockType.release", "threading.Lock.release"),
        ] {
            if q == from {
                return Cow::Borrowed(to);
            }
        }
        q
    }
}

impl SinkTable for StdlibSinkTable {
    fn lookup(&self, qualname: &str) -> Option<SinkHit> {
        let map = stdlib_sink_map();
        if let Some(&hit) = map.get(qualname) {
            return Some(hit);
        }
        let head = qualname.split('.').next().unwrap_or(qualname);
        let may_normalize = matches!(
            head,
            "_io"
                | "_sqlite3"
                | "_socket"
                | "posix"
                | "nt"
                | "_bz2"
                | "_lzma"
                | "_ssl"
                | "_zoneinfo"
                | "zoneinfo"
                | "_hashlib"
                | "_thread"
                | "pathlib"
                | "configparser"
                | "logging"
                | "importlib_metadata"
                | "importlib_resources"
                | "importlib"
                | "sqlite3"
                | "concurrent"
                | "multiprocessing"
                | "smtplib"
                | "imaplib"
                | "ftplib"
                | "threading"
                | "open"
        ) || qualname.contains("_thread.lock.");
        if !may_normalize {
            return None;
        }
        let normalized = Self::normalize(qualname);
        if normalized == qualname {
            return None;
        }
        map.get(normalized.as_ref()).copied()
    }
}

fn stdlib_sink_map() -> &'static FxHashMap<&'static str, SinkHit> {
    static MAP: OnceLock<FxHashMap<&'static str, SinkHit>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map = FxHashMap::default();
        for sink in STDLIB_SINKS {
            map.insert(sink.qualname, sink.hit());
        }
        // Exact aliases for common inference shapes (Class.method without module).
        let aliases: &[(&str, &str)] = &[
            ("socket.connect", "socket.socket.connect"),
            ("socket.accept", "socket.socket.accept"),
            ("socket.recv", "socket.socket.recv"),
            ("socket.recv_into", "socket.socket.recv_into"),
            ("socket.recvfrom", "socket.socket.recvfrom"),
            ("socket.recvfrom_into", "socket.socket.recvfrom_into"),
            ("socket.send", "socket.socket.send"),
            ("socket.sendall", "socket.socket.sendall"),
            ("socket.sendto", "socket.socket.sendto"),
            ("socket.sendfile", "socket.socket.sendfile"),
            ("SSLContext.wrap_socket", "ssl.SSLContext.wrap_socket"),
            ("SSLSocket.do_handshake", "ssl.SSLSocket.do_handshake"),
            ("OpenerDirector.open", "urllib.request.OpenerDirector.open"),
            (
                "HTTPConnection.connect",
                "http.client.HTTPConnection.connect",
            ),
            (
                "HTTPConnection.request",
                "http.client.HTTPConnection.request",
            ),
            (
                "HTTPConnection.getresponse",
                "http.client.HTTPConnection.getresponse",
            ),
            (
                "HTTPSConnection.connect",
                "http.client.HTTPSConnection.connect",
            ),
            (
                "HTTPSConnection.request",
                "http.client.HTTPSConnection.request",
            ),
            (
                "HTTPSConnection.getresponse",
                "http.client.HTTPSConnection.getresponse",
            ),
            ("Popen.wait", "subprocess.Popen.wait"),
            ("Popen.communicate", "subprocess.Popen.communicate"),
            ("Lock.acquire", "threading.Lock.acquire"),
            ("RLock.acquire", "threading.RLock.acquire"),
            ("Event.wait", "threading.Event.wait"),
            ("Thread.join", "threading.Thread.join"),
            ("Queue.get", "queue.Queue.get"),
            ("Queue.put", "queue.Queue.put"),
            (
                "concurrent.futures._base.Future.result",
                "concurrent.futures.Future.result",
            ),
            ("Connection.execute", "sqlite3.Connection.execute"),
            ("Connection.close", "sqlite3.Connection.close"),
            (
                "Connection.executescript",
                "sqlite3.Connection.executescript",
            ),
            ("Cursor.execute", "sqlite3.Cursor.execute"),
            ("Cursor.executemany", "sqlite3.Cursor.executemany"),
            ("Cursor.executescript", "sqlite3.Cursor.executescript"),
            ("Cursor.fetchall", "sqlite3.Cursor.fetchall"),
            ("Cursor.fetchone", "sqlite3.Cursor.fetchone"),
            ("Cursor.__iter__", "sqlite3.Cursor.__iter__"),
            ("Path.read_text", "pathlib.Path.read_text"),
            ("Path.write_text", "pathlib.Path.write_text"),
            ("Path.read_bytes", "pathlib.Path.read_bytes"),
            ("Path.write_bytes", "pathlib.Path.write_bytes"),
            ("Path.open", "pathlib.Path.open"),
            ("Path.mkdir", "pathlib.Path.mkdir"),
            ("Path.rmdir", "pathlib.Path.rmdir"),
            ("Path.unlink", "pathlib.Path.unlink"),
            ("Path.rename", "pathlib.Path.rename"),
            ("Path.replace", "pathlib.Path.replace"),
            ("Path.walk", "pathlib.Path.walk"),
            ("Path.touch", "pathlib.Path.touch"),
            ("Path.exists", "pathlib.Path.exists"),
            ("Path.stat", "pathlib.Path.stat"),
            ("Path.is_file", "pathlib.Path.is_file"),
            ("Path.is_dir", "pathlib.Path.is_dir"),
            ("Path.iterdir", "pathlib.Path.iterdir"),
            ("Path.glob", "pathlib.Path.glob"),
            ("Path.rglob", "pathlib.Path.rglob"),
            ("RawConfigParser.read", "configparser.RawConfigParser.read"),
            ("ConfigParser.read", "configparser.RawConfigParser.read"),
            ("logging.FileHandler.__init__", "logging.FileHandler"),
            (
                "logging.handlers.RotatingFileHandler.__init__",
                "logging.handlers.RotatingFileHandler",
            ),
            (
                "logging.handlers.TimedRotatingFileHandler.__init__",
                "logging.handlers.TimedRotatingFileHandler",
            ),
            (
                "logging.handlers.WatchedFileHandler.__init__",
                "logging.handlers.WatchedFileHandler",
            ),
            (
                "logging.handlers.BaseRotatingHandler.__init__",
                "logging.handlers.BaseRotatingHandler",
            ),
            (
                "Traversable.read_text",
                "importlib.resources.abc.Traversable.read_text",
            ),
            (
                "Traversable.read_bytes",
                "importlib.resources.abc.Traversable.read_bytes",
            ),
            (
                "Traversable.open",
                "importlib.resources.abc.Traversable.open",
            ),
            (
                "Traversable.iterdir",
                "importlib.resources.abc.Traversable.iterdir",
            ),
            (
                "Traversable.is_file",
                "importlib.resources.abc.Traversable.is_file",
            ),
            (
                "Traversable.is_dir",
                "importlib.resources.abc.Traversable.is_dir",
            ),
            ("ZipFile.extractall", "zipfile.ZipFile.extractall"),
            ("ZipFile.extract", "zipfile.ZipFile.extract"),
            ("TarFile.extractall", "tarfile.TarFile.extractall"),
            ("SMTP.sendmail", "smtplib.SMTP.sendmail"),
            ("SMTP.noop", "smtplib.SMTP.noop"),
            ("SMTP.quit", "smtplib.SMTP.quit"),
            ("IMAP4.noop", "imaplib.IMAP4.noop"),
            ("IMAP4.login", "imaplib.IMAP4.login"),
            ("IMAP4.select", "imaplib.IMAP4.select"),
            ("IMAP4.fetch", "imaplib.IMAP4.fetch"),
            ("IMAP4.search", "imaplib.IMAP4.search"),
            ("IMAP4.logout", "imaplib.IMAP4.logout"),
            ("FTP.login", "ftplib.FTP.login"),
            ("HTTPResponse.read", "http.client.HTTPResponse.read"),
            (
                "BaseProcess.join",
                "multiprocessing.process.BaseProcess.join",
            ),
            ("Process.join", "multiprocessing.process.BaseProcess.join"),
            (
                "ThreadPoolExecutor.shutdown",
                "concurrent.futures.ThreadPoolExecutor.shutdown",
            ),
            (
                "ProcessPoolExecutor.shutdown",
                "concurrent.futures.ProcessPoolExecutor.shutdown",
            ),
            (
                "ThreadPoolExecutor.__exit__",
                "concurrent.futures.ThreadPoolExecutor.__exit__",
            ),
            (
                "ProcessPoolExecutor.__exit__",
                "concurrent.futures.ProcessPoolExecutor.__exit__",
            ),
            ("TextIOWrapper.read", "io.TextIOWrapper.read"),
            ("TextIOWrapper.write", "io.TextIOWrapper.write"),
            ("TextIOWrapper.__iter__", "io.TextIOWrapper.__iter__"),
            ("BufferedReader.__iter__", "io.BufferedReader.__iter__"),
            ("FileIO.__iter__", "io.FileIO.__iter__"),
        ];
        for &(alias, canonical) in aliases {
            if let Some(&hit) = map.get(canonical) {
                map.entry(alias).or_insert(hit);
            }
        }
        map
    })
}

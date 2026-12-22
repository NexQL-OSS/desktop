//! Finds PostgreSQL servers on this machine for the welcome page: TCP ports
//! 5432-5435 on localhost, Unix sockets, Docker / Podman containers that
//! publish 5432, and `pg_service.conf` entries.
//!
//! Nothing here logs in or saves anything. A found server only fills the
//! connection form; the person types the credentials and saves it.
//!
//! Privacy: in HIPAA-strict mode the welcome page only runs the passive part
//! ([`Scope::Passive`]: listing socket directories and reading
//! `pg_service.conf`) by itself. Opening TCP connections and running the
//! Docker / Podman CLI waits for a click on "Scan", because unasked network
//! traffic and container listing would be surprising there.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

/// The localhost ports probed over TCP.
pub const PROBE_PORTS: [u16; 4] = [5432, 5433, 5434, 5435];
/// Where PostgreSQL puts its Unix sockets on common systems.
pub const SOCKET_DIRS: [&str; 3] = ["/var/run/postgresql", "/run/postgresql", "/tmp"];
/// PostgreSQL's port inside a container.
const CONTAINER_PORT: u16 = 5432;
const TCP_TIMEOUT: Duration = Duration::from_millis(250);
const CLI_TIMEOUT: Duration = Duration::from_secs(3);

/// How much the scan may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Only reads local files: socket directories and `pg_service.conf`.
    Passive,
    /// Also connects to localhost ports and asks Docker / Podman.
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Tcp,
    Socket,
    Container { runtime: String, name: String },
    Service { file: String },
}

/// A server found on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub source: Source,
    /// What to put in the Host field: an address or a socket directory.
    pub host: String,
    pub port: u16,
    pub database: Option<String>,
    pub user: Option<String>,
    /// A suggested connection name.
    pub name: String,
}

impl Found {
    /// One line under the card title.
    pub fn detail(&self) -> String {
        match &self.source {
            Source::Tcp => format!("localhost:{} (TCP)", self.port),
            Source::Socket => format!("Unix socket in {} (port {})", self.host, self.port),
            Source::Container { runtime, name } => {
                format!("{runtime} container \"{name}\" on localhost:{}", self.port)
            }
            Source::Service { file } => {
                let host = if self.host.is_empty() {
                    "default host"
                } else {
                    &self.host
                };
                format!("service in {file}: {host}:{}", self.port)
            }
        }
    }

    /// The fields the connection form accepts from outside
    /// (`prefill_connection_form`). Never a password.
    pub fn form_args(&self) -> Value {
        let mut args = serde_json::json!({
            "name": self.name,
            "port": self.port.to_string(),
        });
        if !self.host.is_empty() {
            args["host"] = Value::String(self.host.clone());
        }
        if let Some(db) = &self.database {
            args["database"] = Value::String(db.clone());
        }
        if let Some(user) = &self.user {
            args["user"] = Value::String(user.clone());
        }
        args
    }
}

/// The port in a socket file name like `.s.PGSQL.5432`. Lock files and
/// anything else give `None`.
pub fn socket_port(file_name: &str) -> Option<u16> {
    file_name.strip_prefix(".s.PGSQL.")?.parse().ok()
}

/// Servers listening on Unix sockets in `dirs`.
pub fn scan_sockets(dirs: &[&str]) -> Vec<Found> {
    let mut out = Vec::new();
    if !cfg!(unix) {
        return out;
    }
    let mut seen_ports = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut ports: Vec<u16> = entries
            .flatten()
            .filter_map(|e| socket_port(&e.file_name().to_string_lossy()))
            .collect();
        ports.sort_unstable();
        for port in ports {
            // /run/postgresql and /var/run/postgresql are usually one place.
            if seen_ports.contains(&port) {
                continue;
            }
            seen_ports.push(port);
            out.push(Found {
                source: Source::Socket,
                host: (*dir).to_string(),
                port,
                database: None,
                user: None,
                name: format!("local-{port}"),
            });
        }
    }
    out
}

/// True when something on `addr` answers PostgreSQL's SSL request with `S`
/// or `N`: a PostgreSQL server, without logging in.
fn speaks_postgres(addr: SocketAddr) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, TCP_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(TCP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(TCP_TIMEOUT));
    // Length 8, then the SSLRequest code 80877103.
    let request = [0u8, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];
    if stream.write_all(&request).is_err() {
        return false;
    }
    let mut answer = [0u8; 1];
    matches!(stream.read_exact(&mut answer), Ok(()) if answer[0] == b'S' || answer[0] == b'N')
}

/// Servers on localhost's [`PROBE_PORTS`], probed in parallel.
pub fn scan_tcp(ports: &[u16]) -> Vec<Found> {
    let handles: Vec<_> = ports
        .iter()
        .map(|&port| {
            std::thread::spawn(move || {
                speaks_postgres(SocketAddr::from(([127, 0, 0, 1], port))).then_some(port)
            })
        })
        .collect();
    handles
        .into_iter()
        .filter_map(|h| h.join().ok().flatten())
        .map(|port| Found {
            source: Source::Tcp,
            host: "localhost".into(),
            port,
            database: None,
            user: None,
            name: format!("local-{port}"),
        })
        .collect()
}

/// The host ports that a container publishes for its 5432, from Docker's
/// `Ports` string (`0.0.0.0:5433->5432/tcp, [::]:5433->5432/tcp`).
fn docker_port_string(ports: &str) -> Vec<u16> {
    let mut out = Vec::new();
    for mapping in ports.split(',') {
        let Some((host, container)) = mapping.trim().split_once("->") else {
            continue;
        };
        let container_port = container.split('/').next().and_then(|p| p.parse().ok());
        let is_tcp = !container.contains('/') || container.ends_with("/tcp");
        if container_port != Some(CONTAINER_PORT) || !is_tcp {
            continue;
        }
        if let Some(port) = host.rsplit(':').next().and_then(|p| p.parse().ok())
            && !out.contains(&port)
        {
            out.push(port);
        }
    }
    out
}

/// The same from Podman's `Ports` array.
fn podman_port_array(ports: &[Value]) -> Vec<u16> {
    let mut out = Vec::new();
    for mapping in ports {
        let container = mapping.get("container_port").and_then(Value::as_u64);
        let protocol = mapping
            .get("protocol")
            .and_then(Value::as_str)
            .unwrap_or("tcp");
        let host = mapping
            .get("host_port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok());
        if container == Some(u64::from(CONTAINER_PORT))
            && protocol == "tcp"
            && let Some(port) = host
            && !out.contains(&port)
        {
            out.push(port);
        }
    }
    out
}

/// Containers that publish 5432, from `docker ps --format '{{json .}}'` (or
/// Podman's): one JSON object per line. Lines that do not parse are skipped.
pub fn parse_container_ps(runtime: &str, output: &str) -> Vec<Found> {
    let mut out = Vec::new();
    for line in output.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let name = match row.get("Names") {
            Some(Value::String(names)) => names.split(',').next().unwrap_or("").to_string(),
            Some(Value::Array(names)) => names
                .first()
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            _ => String::new(),
        };
        let name = if name.is_empty() {
            row.get("ID")
                .or_else(|| row.get("Id"))
                .and_then(Value::as_str)
                .map(|id| id.chars().take(12).collect())
                .unwrap_or_else(|| "container".into())
        } else {
            name
        };
        let ports = match row.get("Ports") {
            Some(Value::String(ports)) => docker_port_string(ports),
            Some(Value::Array(ports)) => podman_port_array(ports),
            _ => Vec::new(),
        };
        for port in ports {
            out.push(Found {
                source: Source::Container {
                    runtime: runtime.into(),
                    name: name.clone(),
                },
                host: "localhost".into(),
                port,
                database: None,
                user: None,
                name: name.clone(),
            });
        }
    }
    out
}

/// `program` on `PATH`, if it is there.
fn on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
        let exe = dir.join(format!("{program}.exe"));
        exe.is_file().then_some(exe)
    })
}

/// Runs `program args` and returns its stdout, or `None` on any failure or
/// after `timeout` (the child is killed).
fn run_with_timeout(program: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout.read_to_string(&mut buf);
        buf
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().ok()?;
                return status.success().then_some(out);
            }
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Containers from whichever of Docker and Podman is installed. A missing
/// CLI, a stopped daemon or a timeout give nothing.
pub fn scan_containers() -> Vec<Found> {
    let mut out = Vec::new();
    for runtime in ["docker", "podman"] {
        let Some(cli) = on_path(runtime) else {
            continue;
        };
        if let Some(stdout) = run_with_timeout(&cli, &["ps", "--format", "{{json .}}"], CLI_TIMEOUT)
        {
            let label = if runtime == "docker" {
                "Docker"
            } else {
                "Podman"
            };
            out.extend(parse_container_ps(label, &stdout));
        }
    }
    out
}

/// Entries of the `pg_service.conf` files libpq would read.
pub fn scan_services() -> Vec<Found> {
    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(file) = std::env::var_os("PGSERVICEFILE") {
        files.push(file.into());
    } else if let Some(home) = nexql_hub::paths::home_dir() {
        files.push(home.join(".pg_service.conf"));
    }
    match std::env::var_os("PGSYSCONFDIR") {
        Some(dir) => files.push(PathBuf::from(dir).join("pg_service.conf")),
        None if cfg!(unix) => {
            files.push("/etc/postgresql-common/pg_service.conf".into());
            files.push("/etc/pg_service.conf".into());
        }
        None => {}
    }
    let mut out = Vec::new();
    for file in files {
        let Ok(raw) = std::fs::read_to_string(&file) else {
            continue;
        };
        out.extend(services_from(&file.display().to_string(), &raw));
    }
    out
}

/// `pg_service.conf` text as found servers, with the shared importer.
pub fn services_from(file: &str, raw: &str) -> Vec<Found> {
    nexql_hub::import_pg_service_conf(raw)
        .into_iter()
        .map(|conn| Found {
            source: Source::Service { file: file.into() },
            host: conn.host.unwrap_or_default(),
            port: conn.port.unwrap_or(5432),
            database: conn.database,
            user: conn.username,
            name: conn.name,
        })
        .collect()
}

/// One card per local server: a container or socket that serves a port
/// also seen over TCP replaces that TCP entry. Services always stay.
pub fn merge(found: Vec<Found>) -> Vec<Found> {
    let rank = |f: &Found| match f.source {
        Source::Container { .. } => 0,
        Source::Socket => 1,
        Source::Tcp => 2,
        Source::Service { .. } => 3,
    };
    let mut sorted = found;
    sorted.sort_by_key(|f| (rank(f), f.port));
    let mut out: Vec<Found> = Vec::new();
    for f in sorted {
        let duplicate = !matches!(f.source, Source::Service { .. })
            && out
                .iter()
                .any(|o| !matches!(o.source, Source::Service { .. }) && o.port == f.port);
        if !duplicate {
            out.push(f);
        }
    }
    out
}

/// The whole scan. Blocking (up to a few seconds): run it off the UI thread.
pub fn discover(scope: Scope) -> Vec<Found> {
    let mut found = scan_sockets(&SOCKET_DIRS);
    if scope == Scope::Full {
        found.extend(scan_containers());
        found.extend(scan_tcp(&PROBE_PORTS));
    }
    found.extend(scan_services());
    merge(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_the_four_usual_ports() {
        assert_eq!(PROBE_PORTS, [5432, 5433, 5434, 5435]);
    }

    #[test]
    fn socket_file_names_give_their_port() {
        assert_eq!(socket_port(".s.PGSQL.5432"), Some(5432));
        assert_eq!(socket_port(".s.PGSQL.6543"), Some(6543));
        assert_eq!(socket_port(".s.PGSQL.5432.lock"), None);
        assert_eq!(socket_port(".X11-unix"), None);
        assert_eq!(socket_port(".s.PGSQL."), None);
    }

    #[test]
    fn socket_scan_reads_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        for name in [".s.PGSQL.5433", ".s.PGSQL.5433.lock", "other"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let path = dir.path().display().to_string();
        let found = scan_sockets(&[path.as_str(), "/no/such/dir"]);
        if cfg!(unix) {
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].port, 5433);
            assert_eq!(found[0].host, path);
            assert_eq!(found[0].source, Source::Socket);
        } else {
            assert!(found.is_empty());
        }
    }

    #[test]
    fn docker_ps_json_lines_give_published_5432() {
        let out = r#"{"Command":"\"docker-entrypoint.s…\"","ID":"a1b2c3d4e5f6","Image":"postgres:16","Names":"pg16","Ports":"0.0.0.0:5433->5432/tcp, [::]:5433->5432/tcp","State":"running"}
{"ID":"ffff","Image":"redis","Names":"cache","Ports":"0.0.0.0:6379->6379/tcp"}
{"ID":"eeee","Image":"postgres","Names":"internal","Ports":"5432/tcp"}
not json
{"ID":"dddd","Image":"postgis/postgis","Names":"gis,alias","Ports":"127.0.0.1:5434->5432/tcp, 0.0.0.0:8080->80/tcp"}"#;
        let found = parse_container_ps("Docker", out);
        let got: Vec<_> = found.iter().map(|f| (f.name.as_str(), f.port)).collect();
        assert_eq!(got, [("pg16", 5433), ("gis", 5434)]);
        assert_eq!(
            found[0].source,
            Source::Container {
                runtime: "Docker".into(),
                name: "pg16".into()
            }
        );
        assert_eq!(found[0].host, "localhost");
    }

    #[test]
    fn podman_ps_json_lines_give_published_5432() {
        let out = r#"{"Id":"0123456789abcdef","Image":"docker.io/library/postgres:16","Names":["pgpod"],"Ports":[{"host_ip":"","container_port":5432,"host_port":15432,"range":1,"protocol":"tcp"}]}
{"Id":"x","Names":["web"],"Ports":[{"host_ip":"","container_port":80,"host_port":8080,"range":1,"protocol":"tcp"}]}
{"Id":"abcdefabcdefabcdef","Names":[],"Ports":[{"container_port":5432,"host_port":5440,"protocol":"tcp"}]}"#;
        let found = parse_container_ps("Podman", out);
        let got: Vec<_> = found.iter().map(|f| (f.name.as_str(), f.port)).collect();
        assert_eq!(got, [("pgpod", 15432), ("abcdefabcdef", 5440)]);
    }

    #[test]
    fn empty_or_garbage_ps_output_gives_nothing() {
        assert!(parse_container_ps("Docker", "").is_empty());
        assert!(parse_container_ps("Docker", "Cannot connect to the Docker daemon").is_empty());
        assert!(parse_container_ps("Docker", "{\"Ports\": 5}").is_empty());
    }

    #[test]
    fn service_entries_become_cards() {
        let raw = "[analytics]\nhost=db.internal\nport=6432\ndbname=warehouse\nuser=ana\n\n[local]\ndbname=app\n";
        let found = services_from("/home/u/.pg_service.conf", raw);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, "analytics");
        assert_eq!(found[0].host, "db.internal");
        assert_eq!(found[0].port, 6432);
        assert_eq!(found[0].database.as_deref(), Some("warehouse"));
        assert_eq!(found[1].port, 5432);
        assert!(found[1].detail().contains("default host"));
    }

    #[test]
    fn one_card_per_local_port_and_services_kept() {
        let tcp = |port| Found {
            source: Source::Tcp,
            host: "localhost".into(),
            port,
            database: None,
            user: None,
            name: format!("local-{port}"),
        };
        let mut docker = tcp(5433);
        docker.source = Source::Container {
            runtime: "Docker".into(),
            name: "pg".into(),
        };
        let mut socket = tcp(5432);
        socket.source = Source::Socket;
        socket.host = "/run/postgresql".into();
        let mut service = tcp(5432);
        service.source = Source::Service { file: "f".into() };
        let merged = merge(vec![
            tcp(5432),
            tcp(5433),
            docker,
            socket,
            service,
            tcp(5435),
        ]);
        let got: Vec<_> = merged.iter().map(|f| (f.source.clone(), f.port)).collect();
        assert_eq!(merged.len(), 4);
        assert!(matches!(got[0].0, Source::Container { .. }) && got[0].1 == 5433);
        assert_eq!(got[1], (Source::Socket, 5432));
        assert_eq!(got[2], (Source::Tcp, 5435));
        assert!(matches!(got[3].0, Source::Service { .. }));
    }

    #[test]
    fn form_args_never_carry_a_password() {
        let found = Found {
            source: Source::Socket,
            host: "/run/postgresql".into(),
            port: 5432,
            database: Some("app".into()),
            user: Some("me".into()),
            name: "local-5432".into(),
        };
        let args = found.form_args();
        assert_eq!(args["host"], "/run/postgresql");
        assert_eq!(args["port"], "5432");
        assert_eq!(args["database"], "app");
        assert_eq!(args["user"], "me");
        assert!(args.get("password").is_none());
    }

    #[test]
    fn a_closed_port_is_not_reported() {
        // Bind then drop, so the port is very likely closed.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        assert!(scan_tcp(&[port]).is_empty());
    }

    #[test]
    fn a_listener_that_is_not_postgres_is_not_reported() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 8];
                let _ = s.read_exact(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 400\r\n");
            }
        });
        assert!(scan_tcp(&[port]).is_empty());
        server.join().unwrap();
    }

    #[test]
    fn a_listener_answering_the_ssl_request_is_postgres() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 8];
                let _ = s.read_exact(&mut buf);
                assert_eq!(buf, [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f]);
                let _ = s.write_all(b"N");
            }
        });
        let found = scan_tcp(&[port]);
        server.join().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].port, port);
    }

    fn found(source: Source, host: &str, port: u16) -> Found {
        Found {
            source,
            host: host.into(),
            port,
            database: None,
            user: None,
            name: format!("local-{port}"),
        }
    }

    #[test]
    fn each_source_describes_itself_in_one_line() {
        assert_eq!(
            found(Source::Tcp, "localhost", 5433).detail(),
            "localhost:5433 (TCP)"
        );
        assert_eq!(
            found(Source::Socket, "/run/postgresql", 5432).detail(),
            "Unix socket in /run/postgresql (port 5432)"
        );
        let container = found(
            Source::Container {
                runtime: "Podman".into(),
                name: "pgpod".into(),
            },
            "localhost",
            15432,
        );
        assert_eq!(
            container.detail(),
            "Podman container \"pgpod\" on localhost:15432"
        );
        let service = found(
            Source::Service {
                file: "/etc/pg_service.conf".into(),
            },
            "db.internal",
            6432,
        );
        assert_eq!(
            service.detail(),
            "service in /etc/pg_service.conf: db.internal:6432"
        );
    }

    #[test]
    fn form_args_leave_out_what_is_unknown() {
        let bare = found(Source::Service { file: "f".into() }, "", 5432);
        let args = bare.form_args();
        assert!(args.get("host").is_none());
        assert!(args.get("database").is_none());
        assert!(args.get("user").is_none());
        assert_eq!(args["name"], "local-5432");
        assert_eq!(args["port"], "5432");
    }

    #[test]
    fn a_socket_seen_in_two_directories_is_listed_once() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        std::fs::write(first.path().join(".s.PGSQL.5440"), "").unwrap();
        std::fs::write(second.path().join(".s.PGSQL.5440"), "").unwrap();
        std::fs::write(second.path().join(".s.PGSQL.5441"), "").unwrap();
        let a = first.path().display().to_string();
        let b = second.path().display().to_string();
        if cfg!(unix) {
            let found = scan_sockets(&[a.as_str(), b.as_str()]);
            let ports: Vec<u16> = found.iter().map(|f| f.port).collect();
            assert_eq!(ports, [5440, 5441]);
            // The first directory wins for the host field.
            assert_eq!(found[0].host, a);
        }
    }

    #[test]
    fn program_lookup_finds_only_real_files_on_path() {
        if cfg!(unix) {
            let sh = on_path("sh").expect("a POSIX shell is on PATH");
            assert!(sh.is_file());
        }
        assert!(on_path("nexql-no-such-program-anywhere").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_command_keeps_its_stdout_on_success_and_is_killed_on_timeout() {
        let sh = Path::new("/bin/sh");
        if !sh.is_file() {
            return;
        }
        let out = run_with_timeout(sh, &["-c", "echo hello"], Duration::from_secs(2));
        assert_eq!(out.as_deref(), Some("hello\n"));
        assert!(run_with_timeout(sh, &["-c", "exit 3"], Duration::from_secs(2)).is_none());

        let started = Instant::now();
        let slow = run_with_timeout(sh, &["-c", "sleep 30"], Duration::from_millis(150));
        assert!(slow.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "child was not killed"
        );
        assert!(
            run_with_timeout(Path::new("/no/such/binary"), &[], Duration::from_secs(1)).is_none()
        );
    }

    #[test]
    fn passive_discovery_only_reads_local_files() {
        // Sockets and service files only: no TCP probes and no container CLI.
        let found = discover(Scope::Passive);
        assert!(
            found
                .iter()
                .all(|f| matches!(f.source, Source::Socket | Source::Service { .. }))
        );
        // The result is already merged, so merging again changes nothing.
        assert_eq!(merge(found.clone()), found);
    }

    #[test]
    fn services_are_read_from_disk_without_a_password_field() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pg_service.conf");
        std::fs::write(&file, "[svc]\nhost=h\nport=6000\npassword=hunter2\n").unwrap();
        let found = services_from(
            &file.display().to_string(),
            &std::fs::read_to_string(&file).unwrap(),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].port, 6000);
        assert!(!format!("{:?}", found[0]).contains("hunter2"));
        // The whole-machine scan is read-only and always returns a list.
        let _ = scan_services();
    }
}

//! The SSH server of the tests on 127.0.0.1, with SFTP and port forwarding,
//! for walking through the whole window without a real host:
//! `cargo run -p boxfish --example full_sshd`.
//!
//! Prints its port and the port of a small web page to tunnel to. The password
//! is "correct horse"; the shell echoes a line at Ctrl+J. Type `cut` to drop
//! every connection, `files` to list what SFTP holds, `lines` for what the
//! shell received.
//!
//! It also has an invented Docker with a few containers that keep writing:
//! `docker ok`, `missing`, `denied`, `down` or `empty` change what it answers;
//! `docker say NAME TEXT`, `docker flood NAME COUNT`, `docker stop NAME`,
//! `docker start NAME`, `docker rm NAME` and `docker fail WORDS` (the next
//! action fails) do what they say; `docker commands` shows what it was asked.
//! `docker exec` gives a toy shell (`ls`, `exit N`); `docker recreate NAME`
//! makes a container anew and `docker bare NAME` leaves it without a shell.

#[path = "../../core/tests/common/mod.rs"]
mod common;

use common::docker::{Docker, Mode};
use common::{HOME, ServerOptions, TestServer};
use std::io::{BufRead as _, Read as _, Write as _};

fn web() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut socket in listener.incoming().flatten() {
            let _ = socket.read(&mut [0; 2048]);
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\nhello from shop",
            );
        }
    });
    port
}

fn docker_command(docker: &mut Docker, words: &str) {
    let (verb, rest) = words.split_once(' ').unwrap_or((words, ""));
    let (name, text) = rest.split_once(' ').unwrap_or((rest, ""));
    let known = docker.containers.iter().any(|c| c.name == name);
    match verb {
        "ok" => {
            docker.mode = Mode::Ok;
            if docker.containers.is_empty() {
                docker.demo();
            }
        }
        "missing" => docker.mode = Mode::Missing,
        "denied" => docker.mode = Mode::Denied,
        "down" => docker.mode = Mode::Down,
        "empty" => {
            docker.mode = Mode::Ok;
            docker.containers.clear();
        }
        "say" if known => docker.say(name, text),
        "flood" if known => {
            for n in 0..text.parse().unwrap_or(1000) {
                docker.say(name, &format!("flood line {n}"));
            }
        }
        "stop" if known => docker.set_state(name, "exited", "Exited (0) 1 second ago"),
        "start" if known => docker.set_state(name, "running", "Up 1 second"),
        "rm" => docker.remove(name),
        "recreate" if known => docker.recreate(name),
        "bare" if known => docker.get(name).bare = true,
        "fail" => docker.fail_action = Some(rest.to_string()),
        "commands" => {
            for command in &docker.commands {
                println!("{command}");
            }
            println!("followed now: {}", docker.followers);
            println!("shells now: {}", docker.shells);
            println!("typed: {:?}", docker.typed);
        }
        _ => println!("unknown"),
    }
}

/// A shop that keeps working.
fn invent_docker(server: &TestServer) {
    server.state.docker.lock().unwrap().demo();
    let state = server.state.clone();
    std::thread::spawn(move || {
        for n in 1..=u32::MAX {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let mut docker = state.docker.lock().unwrap();
            for (name, line) in [
                ("shop-web", "GET /cart 200"),
                ("shop-api", "GET /cart 200 18ms"),
            ] {
                let running = docker
                    .containers
                    .iter()
                    .any(|c| c.name == name && c.state == "running");
                if running && n % 3 == 0 {
                    docker.say(name, line);
                }
            }
        }
    });
}

fn main() {
    let server = TestServer::start(ServerOptions::default());
    {
        let mut fs = server.state.fs.lock().unwrap();
        for dir in ["shop", "shop/src", "shop/logs", "shop/public"] {
            fs.add_dir(&format!("{HOME}/{dir}"));
        }
        for (path, text) in [
            (
                "shop/src/app.ts",
                "import { cart } from \"./cart\";\n\nexport const port = 3000;\n",
            ),
            ("shop/src/cart.ts", "export const cart = [];\n"),
            ("shop/logs/app.log", "order 48213 paid\n"),
            (
                "shop/docker-compose.yml",
                "services:\n  web:\n    build: .\n",
            ),
            ("shop/README.md", "# Shop\n"),
            (
                "shop/a-very-long-report-about-sales-and-returns-final-v2.csv",
                "a;b\n",
            ),
        ] {
            fs.add_file(&format!("{HOME}/{path}"), text.as_bytes());
        }
    }
    invent_docker(&server);
    println!("ssh {} web {}", server.port, web());
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        match line.trim() {
            "cut" => server.state.kill_connections(),
            "files" => {
                let fs = server.state.fs.lock().unwrap();
                for path in fs.paths() {
                    let size = fs.file(&path).map_or(0, <[u8]>::len);
                    println!("{path} {size}");
                }
            }
            "lines" => println!("{:?}", server.state.shell_lines.lock().unwrap()),
            other => {
                if let Some(words) = other.strip_prefix("docker ") {
                    docker_command(&mut server.state.docker.lock().unwrap(), words);
                }
            }
        }
        println!("done");
    }
}

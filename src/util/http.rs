//! How the app asks servers for something: under one name, with time limits.

use std::time::Duration;

/// Names no person or computer.
pub const USER_AGENT: &str = concat!("MediaFerry/", env!("CARGO_PKG_VERSION"));

const CONNECT: Duration = Duration::from_secs(15);
const STALL: Duration = Duration::from_secs(30);

/// Gives up when a server takes 15 s to pick up. After that `total` limits the
/// whole exchange; without it (large downloads) only 30 s with nothing
/// arriving ends it.
pub fn agent(total: impl Into<Option<Duration>>) -> ureq::AgentBuilder {
    let agent = ureq::AgentBuilder::new()
        .user_agent(USER_AGENT)
        .timeout_connect(CONNECT);
    match total.into() {
        Some(total) => agent.timeout(total),
        // ureq forgets these two when it uses a connection again: one whose
        // server was switched off would be waited for without end
        None => (agent.timeout_read(STALL).timeout_write(STALL)).max_idle_connections(0),
    }
}

/// A server that keeps its connections open between requests, as a Walkman with
/// musicOS does.
#[cfg(test)]
pub mod keeps_open {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Answers `answers` requests with `{}` and is silent from then on. Gives its
    /// address, and how many connections were made to it.
    pub fn serve(answers: usize) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (made, asked) = (Arc::new(AtomicUsize::new(0)), AtomicUsize::new(0));
        let (count, asked) = (Arc::clone(&made), Arc::new(asked));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                count.fetch_add(1, Ordering::SeqCst);
                let asked = Arc::clone(&asked);
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                    while let Some(Ok(line)) = lines.next() {
                        // the empty line that ends a request
                        if line.is_empty() && asked.fetch_add(1, Ordering::SeqCst) < answers {
                            let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
                            let _ = stream.write_all(answer);
                        }
                    }
                });
            }
        });
        (address, made)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_server_that_goes_silent_later_is_given_up_too() {
        let (address, _) = keeps_open::serve(1);
        let url = format!("http://{address}/");
        let (said, heard) = mpsc::channel();
        // on a thread of its own: without the limit it never ends
        std::thread::spawn(move || {
            let agent = agent(None).timeout_read(Duration::from_millis(200)).build();
            let first = agent.get(&url).call().unwrap().into_string().unwrap();
            let _ = said.send((first, agent.get(&url).call().is_err()));
        });
        let ended = heard.recv_timeout(Duration::from_secs(10));
        assert_eq!(ended, Ok(("{}".to_string(), true)));
    }
}

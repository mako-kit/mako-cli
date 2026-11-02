use std::io::{self, BufRead};

use tokio::sync::mpsc;

pub struct LineInput {
    rx: mpsc::UnboundedReceiver<String>,
}

impl LineInput {
    pub fn spawn_stdin() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            let stdin = io::stdin();
            let mut stdin = stdin.lock();
            loop {
                let mut line = String::new();
                match stdin.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Self { rx }
    }

    pub fn from_receiver(rx: mpsc::UnboundedReceiver<String>) -> Self {
        Self { rx }
    }

    pub async fn next_line(&mut self) -> Option<String> {
        self.rx.recv().await
    }
}

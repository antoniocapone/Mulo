//! Tells whoever submitted a job how it is going.

use tokio::sync::mpsc;

const LINES_WAITING: usize = 1000;

#[derive(Clone)]
pub struct Progress(mpsc::Sender<String>);

impl Progress {
    /// Returns the receiving end too, where the lines arrive.
    pub fn new() -> (Progress, mpsc::Receiver<String>) {
        let (sender, receiver) = mpsc::channel(LINES_WAITING);
        (Progress(sender), receiver)
    }

    /// If nobody reads the lines fast enough, some are lost. The job never
    /// waits for them.
    pub fn tell(&self, line: String) {
        let _ = self.0.try_send(line);
    }
}

//! One blocking publisher per server. The existing admission permits bound
//! queued plus in-flight work, including clients that disconnect after upload.
use super::admission::Permit;
use super::{Error, Shared, protocol::Request};
use s3graph::tx::Commit;
use std::sync::mpsc::{Receiver, Sender};
use tokio::sync::oneshot;

type Reply = Result<(Commit, u32), Error>;

pub(super) struct Job {
    state: Shared,
    id: String,
    request: Request,
    _permit: Permit,
    reply: oneshot::Sender<Reply>,
}

pub(super) async fn submit(
    sender: &Sender<Job>,
    state: Shared,
    id: String,
    request: Request,
    permit: Permit,
) -> Reply {
    let (reply, rx) = oneshot::channel();
    sender
        .send(Job {
            state,
            id,
            request,
            _permit: permit,
            reply,
        })
        .map_err(|_| Error::INTERNAL)?;
    rx.await.map_err(|_| Error::INTERNAL)?
}

pub(super) fn run(receiver: Receiver<Job>, limit: usize) {
    while let Ok(first) = receiver.recv() {
        let state = first.state.clone();
        let mut jobs = vec![first];
        jobs.extend(receiver.try_iter().take(limit - 1));
        if jobs.len() < limit {
            // A single bounded collection window, never a delay per client.
            let until = std::time::Instant::now() + std::time::Duration::from_millis(2);
            while jobs.len() < limit {
                let Ok(job) = receiver
                    .recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
                else {
                    break;
                };
                jobs.push(job);
            }
        }
        let requests: Vec<_> = jobs.iter().map(|job| job.request.update(&job.id)).collect();
        let valid: Vec<_> = requests.iter().flatten().copied().collect();
        let mut replies = state
            .graphs
            .apply(&valid, state.max_update_retries)
            .into_iter()
            .map(|r| r.map(|c| (c, 0)).map_err(Error::database));
        let answers: Vec<_> = requests
            .into_iter()
            .map(|r| r.and_then(|_| replies.next().unwrap_or(Err(Error::INTERNAL))))
            .collect();
        for (job, response) in jobs.into_iter().zip(answers) {
            let _ = job.reply.send(response);
        }
    }
}

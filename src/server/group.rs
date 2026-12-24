//! One blocking publisher per server. The existing admission permits bound
//! queued plus in-flight work, including clients that disconnect after upload.
use super::{
    Error, InsertMode, Shared,
    protocol::{Kind, Request},
};
use s3graph::tx::{Commit, CommitGroup, Conflict, GroupUpdate, InsertFilter};
use std::sync::{
    atomic::Ordering::Relaxed,
    mpsc::{Receiver, Sender},
};
use tokio::sync::{OwnedSemaphorePermit, oneshot};

type Reply = Result<(Commit, u32), Error>;

pub(super) struct Job {
    state: Shared,
    id: String,
    request: Request,
    _permit: OwnedSemaphorePermit,
    reply: oneshot::Sender<Reply>,
}

pub(super) async fn submit(
    sender: &Sender<Job>,
    state: Shared,
    id: String,
    request: Request,
    permit: OwnedSemaphorePermit,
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
        // Let arrivals join during pin and HEAD I/O, without delaying a lone writer.
        let base = match state.db.begin_group() {
            Ok(group) => group,
            Err(e) => {
                let _ = first.reply.send(Err(Error::database(e)));
                continue;
            }
        };
        let mut jobs = vec![first];
        jobs.extend(receiver.try_iter().take(limit - 1));
        let requests: Vec<_> = jobs
            .iter()
            .map(|job| {
                let id = job.id.as_str();
                if job.request.kind == Kind::NQuads {
                    Ok(GroupUpdate::NQuads {
                        id,
                        bytes: &job.request.text,
                    })
                } else {
                    job.request
                        .sparql()
                        .map(|text| GroupUpdate::Sparql { id, text })
                }
            })
            .collect();
        let valid: Vec<_> = requests.iter().flatten().copied().collect();
        let replies = match commit(&state, base, &valid) {
            Ok(replies) => replies,
            Err(e) => {
                let error = Error::database(e);
                (0..valid.len()).map(|_| Err(error)).collect()
            }
        };
        let mut replies = replies.into_iter();
        let answers: Vec<_> = requests
            .into_iter()
            .map(|r| r.and_then(|_| replies.next().unwrap_or(Err(Error::INTERNAL))))
            .collect();
        for (job, response) in jobs.into_iter().zip(answers) {
            let _ = job.reply.send(response);
        }
    }
}

fn commit(
    state: &Shared,
    mut base: CommitGroup,
    requests: &[GroupUpdate<'_>],
) -> anyhow::Result<Vec<Reply>> {
    let mut retries = 0;
    loop {
        let result = match &state.insert_filter {
            InsertMode::Indexed => base.commit(requests, None),
            InsertMode::Segments => base.commit(requests, Some(&mut InsertFilter::new(0))),
            InsertMode::Cached(cache) => {
                let mut filter = cache
                    .lock()
                    .map_err(|_| anyhow::anyhow!("insert cache poisoned"))?;
                base.commit(requests, Some(&mut filter))
            }
        };
        match result {
            Ok(outcomes) => {
                return Ok(outcomes
                    .into_iter()
                    .map(|r| r.map(|c| (c, retries)).map_err(Error::database))
                    .collect());
            }
            Err(e) if retries < state.max_update_retries && e.is::<Conflict>() => {
                retries += 1;
                state
                    .metrics
                    .retries
                    .fetch_add(requests.len() as u64, Relaxed);
                super::update::backoff(retries);
                base = state.db.begin_group()?;
            }
            Err(e) => return Err(e),
        }
    }
}

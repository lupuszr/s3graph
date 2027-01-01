//! One dispatcher, with an independent publication queue per busy S3 graph.
//! A Job owns its admission permit through completion, even after disconnect.
use super::admission::Permit;
use super::{Error, Shared, protocol::Request};
use s3graph::tx::Commit;
use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

type Reply = Result<(Commit, u32), Error>;
type Graph = [u8; 32];

pub(super) struct Job {
    state: Shared,
    id: String,
    request: Request,
    _permit: Permit,
    reply: oneshot::Sender<Reply>,
}

pub(super) enum Event {
    Ready(Box<Job>),
    Finished(Graph),
}

pub(super) async fn submit(
    sender: &Sender<Event>,
    state: Shared,
    id: String,
    request: Request,
    permit: Permit,
) -> Reply {
    let (reply, rx) = oneshot::channel();
    sender
        .send(Event::Ready(Box::new(Job {
            state,
            id,
            request,
            _permit: permit,
            reply,
        })))
        .map_err(|_| Error::INTERNAL)?;
    rx.await.map_err(|_| Error::INTERNAL)?
}

// Only the dispatcher touches these structures. None is a barrier for local
// numbering, explicit batches, multi-graph edits and unknown scopes.
struct Queues<T> {
    pending: Vec<(Option<Graph>, T)>,
    running: HashSet<Graph>,
}

impl<T> Queues<T> {
    fn next(&mut self, limit: usize) -> Option<(Option<Graph>, Vec<T>)> {
        let prefix = self.pending.iter().take_while(|(g, _)| g.is_some()).count();
        if prefix == 0 {
            if !self.running.is_empty() || self.pending.is_empty() {
                return None;
            }
            let count = self
                .pending
                .iter()
                .take(limit)
                .take_while(|(g, _)| g.is_none())
                .count();
            let jobs = self.pending.drain(..count).map(|(_, job)| job).collect();
            return Some((None, jobs));
        }
        // Skip busy graphs up to the first barrier. Never let new traffic
        // overtake a waiting cross-graph operation.
        let graph = self.pending[..prefix]
            .iter()
            .find_map(|(g, _)| g.filter(|g| !self.running.contains(g)))?;
        self.running.insert(graph);
        let jobs = self
            .pending
            .extract_if(..prefix, |(g, _)| *g == Some(graph))
            .take(limit)
            .map(|(_, job)| job)
            .collect();
        Some((Some(graph), jobs))
    }
}

// Also unblock the graph if a worker panics. Never hold an extra sender in
// the dispatcher itself, so the channel closes after outstanding work drains.
struct Completion(Sender<Event>, Graph);
impl Drop for Completion {
    fn drop(&mut self) {
        let _ = self.0.send(Event::Finished(self.1));
    }
}

pub(super) fn run(receiver: Receiver<Event>, limit: usize, pool: Handle) {
    let mut queues = Queues {
        pending: Vec::new(),
        running: HashSet::new(),
    };
    while let Ok(first) = receiver.recv() {
        let until = Instant::now() + Duration::from_millis(2);
        let mut event = first;
        let mut collected = 0;
        loop {
            match event {
                Event::Finished(graph) => {
                    queues.running.remove(&graph);
                    if collected == 0 {
                        break;
                    }
                }
                Event::Ready(job) => {
                    let key = if limit > 1 && job.state.graphs.remote() {
                        job.request
                            .update(&job.id)
                            .ok()
                            .and_then(|u| u.publication_graph())
                    } else {
                        None
                    };
                    queues.pending.push((key, *job));
                    collected += 1;
                    if collected == limit {
                        break;
                    }
                }
            }
            let Ok(next) = receiver.recv_timeout(until.saturating_duration_since(Instant::now()))
            else {
                break;
            };
            event = next;
        }
        while let Some((graph, jobs)) = queues.next(limit) {
            if let Some(graph) = graph {
                let sender = jobs[0].state.group_sender.clone().expect("queued writer");
                let done = Completion(sender, graph);
                pool.spawn_blocking(move || {
                    let _done = done;
                    publish(jobs);
                });
            } else {
                // No graph publishers are outstanding at this boundary.
                publish(jobs);
            }
        }
    }
}

fn publish(jobs: Vec<Job>) {
    let state = &jobs[0].state;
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

#[cfg(test)]
mod tests {
    use super::*;

    const A: Option<Graph> = Some([1; 32]);
    const B: Option<Graph> = Some([2; 32]);
    const D: Option<Graph> = Some([3; 32]);

    fn queue(pending: Vec<(Option<Graph>, usize)>) -> Queues<usize> {
        Queues {
            pending,
            running: HashSet::new(),
        }
    }

    #[test]
    fn slow_graph_does_not_block_a_later_group_or_reorder_its_own_edits() {
        let mut q = queue(vec![(A, 0), (B, 1), (A, 2)]);
        assert_eq!(q.next(8), Some((A, vec![0, 2])));
        assert_eq!(q.next(8), Some((B, vec![1])));
        q.running.remove(&B.unwrap());
        q.pending.extend([(A, 3), (D, 4), (A, 5), (B, 6)]);
        assert_eq!(q.next(8), Some((D, vec![4])));
        assert_eq!(q.next(8), Some((B, vec![6])));
        assert_eq!(q.next(8), None);
        q.running.remove(&A.unwrap());
        assert_eq!(q.next(8), Some((A, vec![3, 5])));
    }

    #[test]
    fn cross_graph_operations_drain_prior_graphs_and_stop_later_ones() {
        let mut q = queue(vec![(A, 0), (B, 1), (None, 2), (None, 3), (D, 4), (A, 5)]);
        assert_eq!(q.next(8), Some((A, vec![0])));
        assert_eq!(q.next(8), Some((B, vec![1])));
        q.running.remove(&B.unwrap());
        assert_eq!(q.next(8), None);
        q.running.remove(&A.unwrap());
        assert_eq!(q.next(8), Some((None, vec![2, 3])));
        assert_eq!(q.next(8), Some((D, vec![4])));
        assert_eq!(q.next(8), Some((A, vec![5])));
    }

    #[test]
    fn busy_graph_backlog_respects_group_limit_and_blocks_a_waiting_barrier() {
        let mut q = queue((0..9).map(|i| (A, i)).collect());
        q.pending.extend([(None, 9), (B, 10)]);
        assert_eq!(q.next(8), Some((A, (0..8).collect())));
        assert_eq!(q.next(8), None);
        q.running.remove(&A.unwrap());
        assert_eq!(q.next(8), Some((A, vec![8])));
        assert_eq!(q.next(8), None);
        q.running.remove(&A.unwrap());
        assert_eq!(q.next(8), Some((None, vec![9])));
        assert_eq!(q.next(8), Some((B, vec![10])));
    }
}

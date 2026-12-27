//! One-step interventions with the real policy controlling the remaining turns.
//! The optional second intervention measures the effect of stopping immediately.
use super::*;
use s3graph::zipper::decision::SystemOne;

// None is the extra "defer" candidate, not a request to sample the policy.
type Pick = Option<usize>;
#[derive(Clone)]
struct Step {
    menu: Request,
    pick: Pick,
}
fn winner(r: &Request, d: &Decision) -> Result<Pick> {
    d.validate(r)?;
    let Decision::Choice {
        probabilities,
        abstain,
    } = d
    else {
        anyhow::bail!("expected a choice")
    };
    let mut best = *abstain;
    let mut index = None;
    for (i, &p) in probabilities.iter().enumerate() {
        if p > best {
            index = Some(i);
            best = p;
        } else if p == best {
            index = None;
        }
    }
    Ok(index)
}

// A question-local cache only. Repeated prefixes still count toward the cost
// of every alternative. They just do not run ONNX repeatedly during training.
struct Frozen<'a> {
    model: &'a SystemOne,
    choices: Mutex<HashMap<Vec<u8>, Decision>>,
    votes: Mutex<HashMap<Vec<u8>, Vec<f64>>>,
}
impl FactModel for Frozen<'_> {
    fn score(&self, r: &FactRequest, remaining: Duration) -> Result<Vec<f64>> {
        let key = serde_json::to_vec(r)?;
        let mut scores = self.votes.lock().unwrap();
        if let Some(cached) = scores.get(&key) {
            return Ok(cached.clone());
        }
        let d = self.model.score(r, remaining)?;
        r.validate(&d)?;
        scores.insert(key, d.clone());
        Ok(d)
    }
}
struct Branch<'a> {
    policy: &'a Frozen<'a>,
    forced: &'a [Step],
    visited: Mutex<Vec<Step>>,
}
impl DecisionModel for Branch<'_> {
    fn decide(&self, r: &Request, remaining: Duration) -> Result<Decision> {
        let mut path = self.visited.lock().unwrap();
        let key = serde_json::to_vec(r)?;
        let mut cache = self.policy.choices.lock().unwrap();
        let decision = if let Some(d) = cache.get(&key) {
            d.clone()
        } else {
            let d = self.policy.model.decide(r, remaining)?;
            d.validate(r)?;
            cache.insert(key, d.clone());
            d
        };
        let chosen = winner(r, &decision)?;
        let pick = if let Some(step) = self.forced.get(path.len()) {
            ensure!(&step.menu == r, "counterfactual changed the prefix");
            step.pick
        } else {
            chosen
        };
        path.push(Step {
            menu: r.clone(),
            pick,
        });
        // Preserve the real confidence margin on all unmodified decisions.
        if chosen == pick {
            return Ok(decision);
        }
        intervene(decision, chosen, pick)
    }
}

#[derive(Serialize)]
struct Trial {
    action: Pick,
    actual: usize,
    stops: Vec<usize>,
}
#[derive(Serialize)]
struct Menu {
    input: Request,
    depth: usize,
    on_path: bool,
    trials: Vec<Trial>,
}

fn stops(r: &Request) -> impl Iterator<Item = Pick> {
    std::iter::once(None).chain(indices(r, "Finish via ").map(Some))
}

pub(super) fn collect(
    model: &SystemOne,
    mut execute: impl FnMut(&dyn DecisionModel, &dyn FactModel) -> Result<Value>,
) -> Result<Value> {
    let policy = Frozen {
        model,
        choices: Mutex::default(),
        votes: Mutex::default(),
    };
    let mut runs = vec![];
    let mut menus = vec![];
    let mut run = |forced: &[Step]| -> Result<(usize, Vec<Step>)> {
        let branch = Branch {
            policy: &policy,
            forced,
            visited: Mutex::default(),
        };
        let mut trace = execute(&branch, &policy)?;
        let steps = branch.visited.into_inner().unwrap();
        ensure!(steps.len() >= forced.len(), "unreached intervention");
        trace["path"] = json!(steps.iter().map(|s| s.pick).collect::<Vec<_>>());
        let index = runs.len();
        runs.push(trace);
        Ok((index, steps))
    };
    let (_, baseline) = run(&[])?;
    for (depth, step) in baseline.iter().enumerate() {
        let mut trials = vec![];
        let mut prefix = baseline[..=depth].to_vec();
        for action in std::iter::once(None).chain((0..step.menu.paths.len()).map(Some)) {
            prefix[depth].pick = action;
            let (actual, path) = if step.pick == action {
                (0, baseline.clone())
            } else {
                run(&prefix)?
            };
            let mut alternatives = vec![];
            if let Some(next) = path.get(depth + 1) {
                let mut follow = vec![Trial {
                    action: next.pick,
                    actual,
                    stops: vec![],
                }];
                for pick in stops(&next.menu).filter(|p| *p != next.pick) {
                    prefix.push(Step {
                        menu: next.menu.clone(),
                        pick,
                    });
                    let (index, _) = run(&prefix)?;
                    prefix.pop();
                    alternatives.push(index);
                    follow.push(Trial {
                        action: pick,
                        actual: index,
                        stops: vec![],
                    });
                }
                // Natural states already have a full menu in the outer loop.
                if actual != 0 && follow.len() > 1 {
                    menus.push(Menu {
                        input: next.menu.clone(),
                        depth: depth + 1,
                        on_path: false,
                        trials: follow,
                    });
                }
            }
            trials.push(Trial {
                action,
                actual,
                stops: alternatives,
            });
        }
        menus.push(Menu {
            input: step.menu.clone(),
            depth,
            on_path: true,
            trials,
        });
    }
    Ok(json!({"policy":model.model(),"runs":runs,"menus":menus}))
}

// Finishing can promote a plan by the confidence margin. Exchange scores
// instead of injecting probability one into the alternative under test.
fn intervene(d: Decision, chosen: Pick, pick: Pick) -> Result<Decision> {
    let Decision::Choice {
        mut probabilities,
        abstain,
    } = d
    else {
        anyhow::bail!("expected choice")
    };
    let n = probabilities.len();
    ensure!(
        pick.is_none_or(|p| p < n) && chosen.is_none_or(|p| p < n),
        "invalid intervention"
    );
    probabilities.push(abstain);
    let target = pick.unwrap_or(n);
    let top = probabilities.iter().copied().fold(0.0, f64::max);
    if probabilities.iter().filter(|&&p| p == top).count() > 1 {
        // Break an exact tie using a minimal positive margin.
        let i = probabilities.iter().position(|&p| p == top).unwrap();
        probabilities[i] += 1e-12;
        probabilities.swap(i, target);
    } else {
        probabilities.swap(chosen.unwrap_or(n), target);
    }
    Ok(Decision::Choice {
        abstain: probabilities.pop().unwrap(),
        probabilities,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn menu() -> Request {
        Request {
            question: "Which one?".into(),
            paths: vec!["Follow A".into(), "Finish via B".into()],
            check: None,
            context: None,
        }
    }
    #[test]
    fn intervention_preserves_the_winning_margin() -> Result<()> {
        let r = menu();
        let d = Decision::Choice {
            probabilities: vec![0.61, 0.27],
            abstain: 0.12,
        };
        let selected = winner(&r, &d)?;
        assert_eq!(selected, Some(0));
        let next = intervene(d, selected, Some(1))?;
        assert_eq!(winner(&r, &next)?, Some(1));
        let Decision::Choice {
            ref probabilities,
            abstain,
        } = next
        else {
            unreachable!()
        };
        assert_eq!(probabilities, &[0.27, 0.61]);
        assert_eq!(abstain, 0.12);
        let defer = intervene(next, Some(1), None)?;
        assert_eq!(winner(&r, &defer)?, None);
        assert!(intervene(defer, None, Some(2)).is_err());
        Ok(())
    }
    #[test]
    fn ties_defer_until_an_intervention_breaks_them() -> Result<()> {
        let r = menu();
        let d = Decision::Choice {
            probabilities: vec![0.4, 0.4],
            abstain: 0.2,
        };
        assert_eq!(winner(&r, &d)?, None);
        let forced = intervene(d, None, Some(1))?;
        assert_eq!(winner(&r, &forced)?, Some(1));
        assert_eq!(stops(&r).collect::<Vec<_>>(), [None, Some(1)]);
        Ok(())
    }
}

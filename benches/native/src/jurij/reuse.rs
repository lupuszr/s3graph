//! Balanced six-way comparison on one immutable data layout. This is a
//! separate experiment from the default two-build CI regression gate.
use super::*;

// Reproduce the original four-way experiment independently of server
// defaults. The ordinary two-build gate exercises the actual defaults.
const fn settings(query: bool, dictionary: bool, ibf: bool, json: bool) -> [&'static str; 5] {
    [
        if query {
            "--query-cache-mib=64"
        } else {
            "--query-cache-mib=0"
        },
        if dictionary {
            "--dictionary-cache-mib=16"
        } else {
            "--dictionary-cache-mib=0"
        },
        if ibf {
            "--verify-ibf-once=true"
        } else {
            "--verify-ibf-once=false"
        },
        if json {
            "--fast-json=true"
        } else {
            "--fast-json=false"
        },
        "--tcp-nodelay=false",
    ]
}
const ARMS: [(&str, &[&str]); 6] = [
    ("baseline", &[]),
    ("query", &settings(true, false, false, false)),
    ("dictionary", &settings(false, true, false, false)),
    ("ibf", &settings(false, false, true, false)),
    ("json", &settings(false, false, false, true)),
    ("all", &settings(true, true, true, true)),
];
const ROUNDS: usize = 2 * ARMS.len();

fn order(round: usize) -> [usize; ARMS.len()] {
    let mut ids = std::array::from_fn(|i| (i + round) % ARMS.len());
    if round >= ARMS.len() {
        ids.reverse();
    }
    ids
}

pub(super) fn run(
    opts: &Options,
    stage: &Path,
    cases: &[fixture::Case],
    out: &mut File,
) -> Result<()> {
    let store = Store::new(Engine::Disk, None)?;
    let disk = load(&store, &opts.base, stage)?;
    emit(out, &json!({"disk_mib":disk,"arms":ARMS}))?;
    let mut expected = cases
        .iter()
        .map(|case| {
            case.expected
                .as_ref()
                .map(|v| bindings(&serde_json::to_vec(v)?, case.rows))
                .transpose()
        })
        .collect::<Result<Vec<_>>>()?;
    let mut times = vec![[[[0.; ROUNDS]; 2]; ARMS.len()]; cases.len()];
    for (round, sequence) in (0..ROUNDS).map(order).enumerate() {
        for arm in sequence {
            let (name, args) = ARMS[arm];
            let exe = if arm == 0 {
                &opts.base
            } else {
                &opts.candidate
            };
            for (i, case) in cases.iter().enumerate() {
                let samples = pair(&store, exe, case, &mut expected[i], args)
                    .with_context(|| format!("{} round {} {name}", case.name, round + 1))?;
                emit(
                    out,
                    &json!({"case":case.name, "round":round+1, "arm":name,
                    "first":samples[0], "repeat":samples[1]}),
                )?;
                for (phase, sample) in samples.iter().enumerate() {
                    times[i][arm][phase][round] = sample.ms;
                }
            }
        }
        println!("Validated round {} of {ROUNDS}", round + 1);
    }
    println!("case\tphase\tarm\tmedian_ms\tchange");
    for (case, measurements) in cases.iter().zip(times) {
        for (phase, label) in ["first", "repeat"].iter().enumerate() {
            let mut baseline = 0.;
            for ((name, _), pair) in ARMS.iter().zip(measurements) {
                let mut values = pair[phase];
                values.sort_unstable_by(f64::total_cmp);
                let ms = (values[ROUNDS / 2 - 1] + values[ROUNDS / 2]) / 2.;
                if baseline == 0. {
                    baseline = ms;
                }
                println!(
                    "{}\t{label}\t{name}\t{ms:.2}\t{:+.1}%",
                    case.name,
                    (ms / baseline - 1.) * 100.
                );
            }
        }
    }
    Ok(())
}

#[test]
fn each_arm_runs_twice_in_every_position() {
    for position in 0..ARMS.len() {
        let mut counts = [0; ARMS.len()];
        for sequence in (0..ROUNDS).map(order) {
            counts[sequence[position]] += 1;
        }
        assert_eq!(counts, [2; ARMS.len()]);
    }
    let off = settings(false, false, false, false);
    for (enabled, (_, args)) in ARMS[1..5].iter().enumerate() {
        let mut expected = off;
        expected[enabled] = ARMS[5].1[enabled];
        assert_eq!(*args, expected);
    }
}

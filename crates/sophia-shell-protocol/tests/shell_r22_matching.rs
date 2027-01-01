//! Matching `SP2D` with what a client has read at draft shell revision 22, from
//! the rows that both SDKs share. The answers in them were written by hand.
#![cfg(feature = "experimental-shell-r22")]
use sophia_shell_protocol::shell_r22::{
    OutputBindings,
    discovery::{TargetRole, decode},
    matching::*,
};
use sophia_shell_protocol::{
    ContentAllocationId, ContentGrant, ContentOutputFacts, ContentOutputFactsEntry, ContentOutputId,
};

const GRANT: ContentGrant = ContentGrant {
    connection_epoch: 41,
    content_grant_epoch: 42,
};

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect()
}

fn numbers(text: &str) -> Vec<u64> {
    text.split(['.', '/', 'x', ','])
        .map(|number| number.parse().unwrap())
        .collect()
}

fn list(text: &str) -> impl Iterator<Item = &str> {
    text.split(',').filter(|item| !matches!(*item, "" | "-"))
}

fn outputs(text: &str) -> ContentOutputFacts {
    let (facts, rows) = text.split_once(':').unwrap();
    ContentOutputFacts {
        grant: GRANT,
        facts_generation: facts.parse().unwrap(),
        outputs: list(rows)
            .map(|row| {
                let [id, generation] = numbers(row)[..] else {
                    panic!("{row}")
                };
                ContentOutputFactsEntry {
                    output: ContentOutputId { id, generation },
                    local_width: 1,
                    local_height: 1,
                    scale_numerator: 1,
                    scale_denominator: 1,
                    scale_generation: 1,
                }
            })
            .collect(),
    }
}

fn held(row: &str) -> Held {
    let [
        id,
        generation,
        output,
        output_generation,
        width,
        height,
        binding_generation,
        role,
    ] = numbers(row)[..]
    else {
        panic!("{row}")
    };
    Held {
        allocation: ContentAllocationId { id, generation },
        output: ContentOutputId {
            id: output,
            generation: output_generation,
        },
        width: width.try_into().unwrap(),
        height: height.try_into().unwrap(),
        binding_generation,
        role: match role {
            1 => TargetRole::Bar,
            2 => TargetRole::Popout,
            4 => TargetRole::Overlay,
            _ => panic!("{row}"),
        },
    }
}

fn row(word: &str) -> Row {
    match word {
        "held" => Row::Held,
        "ungranted" => Row::Ungranted,
        "newer" => Row::Newer,
        "stale" => Row::Stale,
        "retiring" => Row::Retiring,
        "mismatch" => Row::Mismatch,
        _ => panic!("{word}"),
    }
}

#[test]
fn every_shared_row_gets_the_answers_of_the_table() {
    let mut seen = 0;
    for line in include_str!("fixtures/shell_r22_matching.tsv").lines() {
        if line.starts_with('#') {
            continue;
        }
        let cells: Vec<_> = line.split('\t').collect();
        let [
            name,
            record,
            pair,
            rows,
            absent,
            without_bar,
            highest,
            facts,
            bindings,
            grants,
            sp2d,
        ] = cells[..]
        else {
            panic!("{line}")
        };
        seen += 1;
        let Ok(discovery) = decode(&bytes(sp2d), true) else {
            assert_eq!(record, "malformed", "{name}");
            continue;
        };
        let [highest_binding, highest_allocation] = numbers(highest)[..] else {
            panic!("{name}")
        };
        let known = Known {
            outputs: &outputs(facts),
            bindings: &OutputBindings::decode(&bytes(bindings), 3).unwrap(),
            held: &list(grants).map(held).collect::<Vec<_>>(),
            highest_binding,
            highest_allocation,
        };
        let matching = match_discovery(&discovery, GRANT, 43, &known);
        let expected = match record {
            "ok" => Some(Matching {
                pair: match pair {
                    "same" => Pair::Same,
                    "differs" => Pair::Differs,
                    "mismatch" => Pair::Mismatch,
                    _ => panic!("{name}"),
                },
                rows: list(rows).map(row).collect(),
                absent: list(absent).map(|id| id.parse().unwrap()).collect(),
                without_bar: list(without_bar).map(|id| id.parse().unwrap()).collect(),
            }),
            "foreign" => None,
            _ => panic!("{name}: {record}"),
        };
        assert_eq!(matching, expected, "{name}");
    }
    assert_eq!(seen, 78);
}

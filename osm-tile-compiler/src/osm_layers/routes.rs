//! Route relations as merged lines: the member ways joined end to end
//! where exactly two of them meet, as JTS's LineMerger does, by node
//! identity.
use std::collections::HashMap;

/// Whether a member with this role is part of the route's path, rather
/// than a stop or platform.
pub(super) fn path_role(role: &str) -> bool {
    !(role.starts_with("platform") || role.starts_with("stop"))
}

/// `chains` (each a way's node IDs) joined at every node where exactly two
/// chain ends meet. Each chain is used once; the order of the result
/// follows the order of the chains.
pub(super) fn merge_chains(chains: Vec<Vec<i64>>) -> Vec<Vec<i64>> {
    let chains: Vec<Vec<i64>> = chains.into_iter().filter(|c| c.len() >= 2).collect();
    let mut ends: HashMap<i64, Vec<(usize, bool)>> = HashMap::new();
    for (index, chain) in chains.iter().enumerate() {
        ends.entry(chain[0]).or_default().push((index, true));
        ends.entry(*chain.last().expect("two nodes"))
            .or_default()
            .push((index, false));
    }
    let degree = |node: i64| ends.get(&node).map_or(0, Vec::len);
    let mut used = vec![false; chains.len()];
    let mut merged = Vec::new();
    // Lines start at ends where they cannot go on; what is left are loops.
    for loops in [false, true] {
        for start in 0..chains.len() {
            if used[start] {
                continue;
            }
            let chain = &chains[start];
            let mut line = if loops || degree(chain[0]) != 2 {
                chain.clone()
            } else if degree(*chain.last().expect("two nodes")) != 2 {
                chain.iter().rev().copied().collect()
            } else {
                continue;
            };
            used[start] = true;
            loop {
                let tail = *line.last().expect("two nodes");
                if degree(tail) != 2 {
                    break;
                }
                let Some(&(next, at_start)) = ends[&tail].iter().find(|(index, _)| !used[*index])
                else {
                    break;
                };
                used[next] = true;
                if at_start {
                    line.extend_from_slice(&chains[next][1..]);
                } else {
                    line.extend(chains[next].iter().rev().skip(1));
                }
            }
            merged.push(line);
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_ways_in_either_direction() {
        // 1-2-3, then 5-4-3 backwards, then 5-6.
        let merged = merge_chains(vec![vec![1, 2, 3], vec![5, 4, 3], vec![5, 6]]);
        assert_eq!(merged, vec![vec![1, 2, 3, 4, 5, 6]]);
    }

    #[test]
    fn stops_at_junctions_and_keeps_loops() {
        // A fork at 3, and a separate loop 10-11-12-10 made of two ways.
        let merged = merge_chains(vec![
            vec![1, 2, 3],
            vec![3, 4],
            vec![3, 5],
            vec![10, 11, 12],
            vec![12, 10],
        ]);
        assert_eq!(
            merged,
            vec![vec![1, 2, 3], vec![3, 4], vec![3, 5], vec![10, 11, 12, 10]]
        );
    }

    #[test]
    fn starts_from_the_free_end() {
        let merged = merge_chains(vec![vec![2, 3], vec![1, 2]]);
        assert_eq!(merged, vec![vec![3, 2, 1]]);
        assert!(path_role("") && path_role("forward") && !path_role("platform_exit_only"));
    }
}

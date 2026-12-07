//! Minimal dependency-free unified diff used for dry-run previews.

const CONTEXT: usize = 3;
/// Above this many LCS cells the diff falls back to one replace-everything hunk.
const MAX_CELLS: usize = 4_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Equal,
    Delete,
    Insert,
}

/// Renders a unified diff (`diff -u` style). Returns an empty string when equal.
pub fn unified_diff(old: &str, new: &str, old_label: &str, new_label: &str) -> String {
    if old == new {
        return String::new();
    }
    let a: Vec<&str> = old.split_inclusive('\n').collect();
    let b: Vec<&str> = new.split_inclusive('\n').collect();
    let script = edit_script(&a, &b);

    // Position (old index, new index) before each op.
    let mut positions = Vec::with_capacity(script.len() + 1);
    let (mut i, mut j) = (0usize, 0usize);
    for (op, _) in &script {
        positions.push((i, j));
        match op {
            Op::Equal => {
                i += 1;
                j += 1;
            }
            Op::Delete => i += 1,
            Op::Insert => j += 1,
        }
    }
    positions.push((i, j));

    let changes: Vec<usize> = script
        .iter()
        .enumerate()
        .filter(|(_, (op, _))| *op != Op::Equal)
        .map(|(index, _)| index)
        .collect();

    let mut output = format!("--- {old_label}\n+++ {new_label}\n");
    let mut cursor = 0;
    while cursor < changes.len() {
        let first = changes[cursor];
        let mut last = first;
        while cursor + 1 < changes.len() && changes[cursor + 1] <= last + 2 * CONTEXT + 1 {
            cursor += 1;
            last = changes[cursor];
        }
        cursor += 1;
        let start = first.saturating_sub(CONTEXT);
        let end = (last + CONTEXT + 1).min(script.len());
        let (old_start, new_start) = positions[start];
        let (old_end, new_end) = positions[end];
        let (old_len, new_len) = (old_end - old_start, new_end - new_start);
        let header_start = |start: usize, len: usize| if len == 0 { start } else { start + 1 };
        output.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            header_start(old_start, old_len),
            old_len,
            header_start(new_start, new_len),
            new_len
        ));
        for (op, line) in &script[start..end] {
            output.push(match op {
                Op::Equal => ' ',
                Op::Delete => '-',
                Op::Insert => '+',
            });
            output.push_str(line);
            if !line.ends_with('\n') {
                output.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    output
}

fn edit_script<'a>(a: &[&'a str], b: &[&'a str]) -> Vec<(Op, &'a str)> {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (mid_a, mid_b) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);

    let mut script: Vec<(Op, &str)> = a[..prefix].iter().map(|l| (Op::Equal, *l)).collect();
    let (n, m) = (mid_a.len(), mid_b.len());
    if (n + 1).saturating_mul(m + 1) > MAX_CELLS {
        script.extend(mid_a.iter().map(|l| (Op::Delete, *l)));
        script.extend(mid_b.iter().map(|l| (Op::Insert, *l)));
    } else {
        // lcs[i][j] = LCS length of mid_a[i..] and mid_b[j..].
        let width = m + 1;
        let mut lcs = vec![0u32; (n + 1) * width];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i * width + j] = if mid_a[i] == mid_b[j] {
                    lcs[(i + 1) * width + j + 1] + 1
                } else {
                    lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if mid_a[i] == mid_b[j] {
                script.push((Op::Equal, mid_a[i]));
                i += 1;
                j += 1;
            } else if lcs[(i + 1) * width + j] >= lcs[i * width + j + 1] {
                script.push((Op::Delete, mid_a[i]));
                i += 1;
            } else {
                script.push((Op::Insert, mid_b[j]));
                j += 1;
            }
        }
        script.extend(mid_a[i..].iter().map(|l| (Op::Delete, *l)));
        script.extend(mid_b[j..].iter().map(|l| (Op::Insert, *l)));
    }
    script.extend(a[a.len() - suffix..].iter().map(|l| (Op::Equal, *l)));
    script
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_inputs_produce_no_diff() {
        assert_eq!(unified_diff("a\n", "a\n", "a", "b"), "");
    }

    #[test]
    fn single_line_change_has_context() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n";
        let new = "1\n2\n3\n4\nFIVE\n6\n7\n8\n";
        let diff = unified_diff(old, new, "a/x", "b/x");
        assert_eq!(
            diff,
            "--- a/x\n+++ b/x\n@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+FIVE\n 6\n 7\n 8\n"
        );
    }

    #[test]
    fn creation_and_missing_newline() {
        let diff = unified_diff("", "x", "/dev/null", "b/f");
        assert_eq!(
            diff,
            "--- /dev/null\n+++ b/f\n@@ -0,0 +1,1 @@\n+x\n\\ No newline at end of file\n"
        );
    }
}

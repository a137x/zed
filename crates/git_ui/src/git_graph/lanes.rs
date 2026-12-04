//! The lanes of VS Code's source control graph, for the Source Control panel.
//!
//! Ported from VS Code's `scmHistory.ts` through vsrustium's `scm_history.rs` and `scm_graph_view.rs`:
//!
//! MIT License
//!
//! Copyright (c) 2026 - present Artur Rok
//! Copyright (c) 2015 - present Microsoft Corporation
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all
//! copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! SOFTWARE.

use collections::HashMap;
use git::Oid;
use git::repository::InitialGraphCommitData;
use std::ops::Range;
use std::sync::Arc;

pub const ROW_HEIGHT: f32 = 22.;
pub const LANE_WIDTH: f32 = 11.;
pub const CIRCLE_RADIUS: f32 = 4.;
pub const CIRCLE_STROKE_WIDTH: f32 = 2.;
const CURVE_RADIUS: f32 = 5.;
const PALETTE_LEN: usize = 5;
/// How many rows between two saved lane states. A row further back is rebuilt
/// from the nearest one, so the whole history does not stay in memory.
pub const CHECKPOINT_INTERVAL: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneColor {
    /// The checked out branch.
    CurrentRef,
    /// The upstream of the checked out branch.
    RemoteRef,
    /// Every other branch, in turn.
    Palette(usize),
}

impl LaneColor {
    pub fn accent_index(self) -> u32 {
        match self {
            LaneColor::CurrentRef => 0,
            LaneColor::RemoteRef => 1,
            LaneColor::Palette(index) => index as u32 + 2,
        }
    }
}

/// A vertical line waiting for `commit` further down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lane {
    pub commit: Oid,
    pub color: LaneColor,
}

/// The lanes entering a commit's row at the top and leaving it at the bottom.
#[derive(Clone, Debug)]
pub struct LaneRow {
    pub commit: Oid,
    pub parents: Arc<[Oid]>,
    pub input: Arc<[Lane]>,
    pub output: Arc<[Lane]>,
}

/// The lanes between two rows. Rows are laid out from the nearest checkpoint
/// before them, so only these snapshots and the rows on screen stay in memory.
#[derive(Clone, Debug)]
pub struct LaneCheckpoint {
    /// The index of the row that receives these lanes as input.
    pub row: usize,
    pub output: Arc<[Lane]>,
    pub next_color: usize,
}

/// The result of laying out a batch of commits away from the foreground.
pub struct LaneAppend {
    pub start_row: usize,
    pub checkpoints: Vec<LaneCheckpoint>,
    pub rows: usize,
    pub next_color: usize,
    pub first_commit: Option<Oid>,
    pub last_commit: Option<Oid>,
}

pub struct LaneLayout {
    /// The rows near the last rendered range, starting at `first_row`.
    pub rows: Vec<LaneRow>,
    first_row: usize,
    row_count: usize,
    checkpoints: Vec<LaneCheckpoint>,
    next_color: usize,
    first_commit: Option<Oid>,
    last_commit: Option<Oid>,
}

impl Default for LaneLayout {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            first_row: 0,
            row_count: 0,
            checkpoints: vec![LaneCheckpoint {
                row: 0,
                output: Arc::from([]),
                next_color: 0,
            }],
            next_color: 0,
            first_commit: None,
            last_commit: None,
        }
    }
}

impl LaneLayout {
    pub fn row_count(&self) -> usize {
        self.row_count
    }

    pub fn first_commit(&self) -> Option<Oid> {
        self.first_commit
    }

    pub fn last_commit(&self) -> Option<Oid> {
        self.last_commit
    }

    pub fn row(&self, index: usize) -> Option<LaneRow> {
        self.rows.get(index.checked_sub(self.first_row)?).cloned()
    }

    pub fn covers(&self, range: Range<usize>) -> bool {
        self.first_row <= range.start && range.end <= self.first_row + self.rows.len()
    }

    pub fn set_window(&mut self, first_row: usize, rows: Vec<LaneRow>) {
        self.first_row = first_row;
        self.rows = rows;
    }

    /// The nearest saved state at or before `index`.
    pub fn checkpoint_before(&self, index: usize) -> LaneCheckpoint {
        self.checkpoints
            .iter()
            .rev()
            .find(|checkpoint| checkpoint.row <= index)
            .cloned()
            .unwrap_or_else(|| LaneCheckpoint {
                row: 0,
                output: Arc::from([]),
                next_color: 0,
            })
    }

    /// Rebuilds the rows for `commits`, which begin at `start.row`.
    pub fn compute_rows(
        start: &LaneCheckpoint,
        commits: &[Arc<InitialGraphCommitData>],
        labels: &HashMap<Oid, LaneColor>,
    ) -> Vec<LaneRow> {
        let mut output = start.output.clone();
        let mut next_color = start.next_color;
        commits
            .iter()
            .map(|commit| {
                let row = advance(
                    output.clone(),
                    commit.sha,
                    &commit.parents,
                    labels,
                    &mut next_color,
                );
                output = row.output.clone();
                row
            })
            .collect()
    }

    /// Lays out `commits` starting after `start` without keeping every row, so
    /// it can run on a background thread.
    pub fn append_from(
        start: LaneCheckpoint,
        commits: &[Arc<InitialGraphCommitData>],
        labels: &HashMap<Oid, LaneColor>,
    ) -> LaneAppend {
        let mut output = start.output.clone();
        let mut next_color = start.next_color;
        let mut checkpoints = Vec::new();
        let mut rows = 0;
        for commit in commits {
            let row = advance(
                output.clone(),
                commit.sha,
                &commit.parents,
                labels,
                &mut next_color,
            );
            output = row.output;
            rows += 1;
            if (start.row + rows).is_multiple_of(CHECKPOINT_INTERVAL) {
                checkpoints.push(LaneCheckpoint {
                    row: start.row + rows,
                    output: output.clone(),
                    next_color,
                });
            }
        }
        if rows > 0 {
            checkpoints.push(LaneCheckpoint {
                row: start.row + rows,
                output,
                next_color,
            });
        }
        LaneAppend {
            start_row: start.row,
            checkpoints,
            rows,
            next_color,
            first_commit: commits.first().map(|commit| commit.sha),
            last_commit: commits.last().map(|commit| commit.sha),
        }
    }

    pub fn append(&mut self, appended: LaneAppend) {
        if appended.start_row != self.row_count {
            self.rows.clear();
            self.first_row = appended.start_row;
        }
        self.row_count = appended.start_row + appended.rows;
        self.next_color = appended.next_color;
        self.checkpoints
            .retain(|checkpoint| checkpoint.row <= appended.start_row);
        self.checkpoints.extend(appended.checkpoints);
        if self.first_commit.is_none() {
            self.first_commit = appended.first_commit;
        }
        if appended.last_commit.is_some() {
            self.last_commit = appended.last_commit;
        }
    }

    /// Adds the next commit. `labels` holds the commits with a color of their own (the current branch and its upstream).
    #[cfg(test)]
    pub fn push(&mut self, commit: Oid, parents: &[Oid], labels: &HashMap<Oid, LaneColor>) {
        let input = self.rows.last().map_or_else(
            || {
                self.checkpoints
                    .last()
                    .map_or_else(|| Arc::from([]), |checkpoint| checkpoint.output.clone())
            },
            |row| row.output.clone(),
        );
        let row = advance(input, commit, parents, labels, &mut self.next_color);
        self.row_count += 1;
        if self.first_commit.is_none() {
            self.first_commit = Some(commit);
        }
        self.last_commit = Some(commit);
        if self.row_count.is_multiple_of(CHECKPOINT_INTERVAL) {
            self.checkpoints.push(LaneCheckpoint {
                row: self.row_count,
                output: row.output.clone(),
                next_color: self.next_color,
            });
        }
        self.rows.push(row);
    }
}

fn advance(
    input: Arc<[Lane]>,
    commit: Oid,
    parents: &[Oid],
    labels: &HashMap<Oid, LaneColor>,
    next_color: &mut usize,
) -> LaneRow {
    let mut output = Vec::with_capacity(input.len() + parents.len());

    let mut first_parent_added = false;
    for lane in input.iter() {
        if lane.commit != commit {
            output.push(*lane);
        } else if let Some(first_parent) = parents.first()
            && !first_parent_added
        {
            output.push(Lane {
                commit: *first_parent,
                color: labels.get(&commit).copied().unwrap_or(lane.color),
            });
            first_parent_added = true;
        }
    }

    for (index, parent) in parents
        .iter()
        .enumerate()
        .skip(usize::from(first_parent_added))
    {
        let labeled = if index == 0 { &commit } else { parent };
        let color = labels.get(labeled).copied().unwrap_or_else(|| {
            let color = LaneColor::Palette(*next_color);
            *next_color = (*next_color + 1) % PALETTE_LEN;
            color
        });
        output.push(Lane {
            commit: *parent,
            color,
        });
    }

    LaneRow {
        commit,
        parents: parents.into(),
        input,
        output: output.into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    Move(f32, f32),
    Line(f32, f32),
    Arc {
        radius: f32,
        sweep: bool,
        x: f32,
        y: f32,
    },
}

fn lane_x(index: usize) -> f32 {
    LANE_WIDTH * (index + 1) as f32
}

impl LaneRow {
    fn input_index(&self) -> Option<usize> {
        self.input
            .iter()
            .position(|lane| lane.commit == self.commit)
    }

    /// The column of the commit's circle.
    pub fn circle_index(&self) -> usize {
        self.input_index().unwrap_or(self.input.len())
    }

    pub fn circle_x(&self) -> f32 {
        lane_x(self.circle_index())
    }

    pub fn circle_color(&self) -> LaneColor {
        let index = self.circle_index();
        // A root commit's lane ends here, so the output lane at its column belongs to another branch.
        let output = (!self.parents.is_empty())
            .then(|| self.output.get(index))
            .flatten();
        output
            .or_else(|| self.input.get(index))
            .map_or(LaneColor::CurrentRef, |lane| lane.color)
    }

    /// The text starts after the lanes of this row only.
    pub fn width(&self) -> f32 {
        lane_x(self.input.len().max(self.output.len()).max(1))
    }

    /// The columns and colors entering this row, for a row drawn without a commit.
    pub fn input_lanes(&self) -> impl Iterator<Item = (f32, LaneColor)> + '_ {
        self.input
            .iter()
            .enumerate()
            .map(|(index, lane)| (lane_x(index), lane.color))
    }

    pub fn paths(&self) -> Vec<(LaneColor, Vec<Segment>)> {
        use Segment::*;

        let input_index = self.input_index();
        let circle_index = self.circle_index();
        let circle_x = lane_x(circle_index);
        let middle = ROW_HEIGHT / 2.;
        let mut paths = Vec::new();

        let mut output_index = 0;
        for (index, lane) in self.input.iter().enumerate() {
            let x = lane_x(index);
            if lane.commit == self.commit {
                if index != circle_index {
                    // Another branch that started from this commit joins it.
                    let curve = Arc {
                        radius: LANE_WIDTH,
                        sweep: true,
                        x: x - LANE_WIDTH,
                        y: middle,
                    };
                    paths.push((lane.color, vec![Move(x, 0.), curve, Line(circle_x, middle)]));
                } else if !self.parents.is_empty() {
                    output_index += 1;
                }
                continue;
            }
            if self
                .output
                .get(output_index)
                .is_none_or(|next| next.commit != lane.commit)
            {
                continue;
            }
            let output_x = lane_x(output_index);
            let segments = if index == output_index {
                vec![Move(x, 0.), Line(x, ROW_HEIGHT)]
            } else {
                vec![
                    Move(x, 0.),
                    Line(x, 6.),
                    Arc {
                        radius: CURVE_RADIUS,
                        sweep: true,
                        x: x - CURVE_RADIUS,
                        y: middle,
                    },
                    Line(output_x + CURVE_RADIUS, middle),
                    Arc {
                        radius: CURVE_RADIUS,
                        sweep: false,
                        x: output_x,
                        y: middle + CURVE_RADIUS,
                    },
                    Line(output_x, ROW_HEIGHT),
                ]
            };
            paths.push((lane.color, segments));
            output_index += 1;
        }

        // A merge's other parents branch off to the right.
        for parent in self.parents.iter().skip(1) {
            let Some(parent_index) = self.output.iter().rposition(|lane| lane.commit == *parent)
            else {
                continue;
            };
            let start = Move(lane_x(parent_index) - LANE_WIDTH, middle);
            let curve = Arc {
                radius: LANE_WIDTH,
                sweep: true,
                x: lane_x(parent_index),
                y: ROW_HEIGHT,
            };
            paths.push((
                self.output[parent_index].color,
                vec![start, curve, start, Line(circle_x, middle)],
            ));
        }

        if let Some(index) = input_index {
            paths.push((
                self.input[index].color,
                vec![Move(circle_x, 0.), Line(circle_x, middle)],
            ));
        }
        if !self.parents.is_empty() {
            paths.push((
                self.circle_color(),
                vec![Move(circle_x, middle), Line(circle_x, ROW_HEIGHT)],
            ));
        }
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(name: char) -> Oid {
        name.to_string().repeat(40).parse().unwrap()
    }

    /// `"a:bc"` is commit a with the parents b and c.
    fn layout(commits: &[&str], labels: &[(char, LaneColor)]) -> LaneLayout {
        let labels = labels
            .iter()
            .map(|(name, color)| (oid(*name), *color))
            .collect();
        let mut layout = LaneLayout::default();
        for commit in commits {
            let (commit, parents) = commit.split_once(':').unwrap();
            let parents: Vec<_> = parents.chars().map(oid).collect();
            layout.push(oid(commit.chars().next().unwrap()), &parents, &labels);
        }
        layout
    }

    fn output(row: &LaneRow) -> Vec<Oid> {
        row.output.iter().map(|lane| lane.commit).collect()
    }

    #[test]
    fn a_linear_history_stays_in_one_lane() {
        let layout = layout(&["a:b", "b:c", "c:"], &[('a', LaneColor::CurrentRef)]);
        for row in &layout.rows {
            assert_eq!(row.circle_index(), 0);
            assert_eq!(row.circle_color(), LaneColor::CurrentRef);
            assert_eq!(row.width(), LANE_WIDTH * 2.);
        }
        assert!(layout.rows[2].output.is_empty());
    }

    #[test]
    fn a_merge_opens_a_lane_that_closes_at_the_fork() {
        let layout = layout(&["a:bc", "c:d", "b:d", "d:e"], &[]);
        assert_eq!(output(&layout.rows[0]), [oid('b'), oid('c')]);
        assert_eq!(layout.rows[1].circle_index(), 1);
        assert_eq!(output(&layout.rows[2]), [oid('d'), oid('d')]);
        assert_eq!(layout.rows[3].circle_index(), 0);
        assert_eq!(output(&layout.rows[3]), [oid('e')]);
        assert_ne!(
            layout.rows[0].output[0].color,
            layout.rows[0].output[1].color
        );
    }

    #[test]
    fn a_root_commit_ends_only_its_own_lane() {
        let layout = layout(&["a:b", "c:d", "b:", "d:e"], &[]);
        let root = &layout.rows[2];
        assert_eq!(output(root), [oid('d')]);
        assert_eq!(root.circle_color(), layout.rows[0].circle_color());
        assert_ne!(root.circle_color(), root.output[0].color);
        // Lane d moves from the second column to the first.
        let moved = &root.paths()[0];
        assert_eq!(moved.1.first(), Some(&Segment::Move(LANE_WIDTH * 2., 0.)));
        assert_eq!(moved.1.last(), Some(&Segment::Line(LANE_WIDTH, ROW_HEIGHT)));
        assert_eq!(layout.rows[3].circle_index(), 0);
    }

    fn numbered_oid(index: usize) -> Oid {
        let mut bytes = [0u8; 20];
        bytes[12..].copy_from_slice(&(index as u64).to_be_bytes());
        Oid::from_bytes(&bytes).expect("test oid should be valid")
    }

    fn linear_commits(count: usize) -> Vec<Arc<InitialGraphCommitData>> {
        (0..count)
            .map(|index| {
                Arc::new(InitialGraphCommitData {
                    sha: numbered_oid(index),
                    parents: [numbered_oid(index + 1)].into_iter().collect(),
                    ref_names: Vec::new(),
                })
            })
            .collect()
    }

    #[test]
    fn far_rows_are_rebuilt_from_checkpoints() {
        let commits = linear_commits(5000);
        let labels = HashMap::default();

        let mut reference = LaneLayout::default();
        for commit in &commits {
            reference.push(commit.sha, &commit.parents, &labels);
        }

        let mut layout = LaneLayout::default();
        let appended = LaneLayout::append_from(layout.checkpoint_before(0), &commits, &labels);
        layout.append(appended);
        assert_eq!(layout.row_count(), commits.len());
        assert_eq!(layout.first_commit(), Some(commits[0].sha));
        assert_eq!(layout.last_commit(), Some(commits[commits.len() - 1].sha));
        assert!(
            layout.checkpoints.len() <= commits.len() / CHECKPOINT_INTERVAL + 2,
            "only a few lane states should be kept, got {}",
            layout.checkpoints.len()
        );

        for first in [0, 200, 2048, 4096] {
            let start = layout.checkpoint_before(first);
            let end = (first + 5).min(commits.len());
            let batch: Vec<_> = commits[start.row..end].to_vec();
            let rows = LaneLayout::compute_rows(&start, &batch, &labels);
            assert!(start.row <= first);
            for (index, row) in (start.row..end).zip(&rows) {
                let expected = &reference.rows[index];
                assert_eq!(row.commit, expected.commit);
                assert_eq!(row.parents, expected.parents);
                assert_eq!(row.input, expected.input);
                assert_eq!(row.output, expected.output);
            }
        }

        let start = layout.checkpoint_before(4096);
        let batch: Vec<_> = commits[start.row..4106].to_vec();
        layout.set_window(start.row, LaneLayout::compute_rows(&start, &batch, &labels));
        assert!(layout.covers(4096..4106));
        assert_eq!(
            layout.row(4096).map(|row| row.commit),
            Some(commits[4096].sha)
        );
        assert!(layout.rows.len() <= CHECKPOINT_INTERVAL + 10);
    }
}

use super::SplitSide;
use crate::editing::panes::{Axis, Direction};

pub type PaneId = usize;
const SCALE: u32 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneArea {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl PaneArea {
    fn span(self, axis: Axis) -> u16 {
        match axis {
            Axis::Columns => self.width,
            Axis::Rows => self.height,
        }
    }
    fn divide(self, axis: Axis, first: u16) -> (Self, Self) {
        match axis {
            Axis::Columns => (
                Self {
                    width: first,
                    ..self
                },
                Self {
                    x: self.x + first + 1,
                    width: self.width - first - 1,
                    ..self
                },
            ),
            Axis::Rows => (
                Self {
                    height: first,
                    ..self
                },
                Self {
                    y: self.y + first + 1,
                    height: self.height - first - 1,
                    ..self
                },
            ),
        }
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) enum Tree<T = PaneId> {
    Leaf(T),
    Split {
        axis: Axis,
        share: u32,
        first: Box<Self>,
        second: Box<Self>,
    },
}

impl<T> Tree<T> {
    /// Keep surviving windows in place, collapsing a split if either side disappears.
    pub(super) fn filter_map<U>(&self, f: &mut impl FnMut(&T) -> Option<U>) -> Option<Tree<U>> {
        match self {
            Self::Leaf(value) => f(value).map(Tree::Leaf),
            Self::Split {
                axis,
                share,
                first,
                second,
            } => match (first.filter_map(f), second.filter_map(f)) {
                (Some(first), Some(second)) => Some(Tree::Split {
                    axis: *axis,
                    share: (*share).min(SCALE),
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (first, second) => first.or(second),
            },
        }
    }

    pub(super) fn count(&self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Split { first, second, .. } => first.count() + second.count(),
        }
    }
}

impl Tree {
    pub(super) fn ids(&self, ids: &mut Vec<PaneId>) {
        match self {
            Self::Leaf(id) => ids.push(*id),
            Self::Split { first, second, .. } => {
                first.ids(ids);
                second.ids(ids);
            }
        }
    }

    pub(super) fn join(axis: Axis, first: Self, second: Self) -> Self {
        Self::Split {
            axis,
            share: SCALE / 2,
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    pub(super) fn prepend_sidebar(&self, area: PaneArea, id: PaneId) -> Option<Self> {
        let available = area.width.checked_sub(1)?;
        let left = (available / 3)
            .clamp(18, 36)
            .min(available.saturating_sub(1) / 2)
            .min(available.checked_sub(self.minimum(Axis::Columns))?);
        if left < 18 || area.height < self.minimum(Axis::Rows) {
            return None;
        }
        // Round up so conversion back to cell widths never drops below 18.
        Some(Self::Split {
            axis: Axis::Columns,
            share: (u32::from(left) * SCALE).div_ceil(u32::from(available)),
            first: Box::new(Self::Leaf(id)),
            second: Box::new(self.clone()),
        })
    }

    pub(super) fn append_bottom(
        &self,
        area: PaneArea,
        id: PaneId,
        max_height: u16,
    ) -> Option<Self> {
        let available = area.height.checked_sub(1)?;
        let bottom = (available / 3)
            .clamp(2, max_height)
            .min(available.checked_sub(self.minimum(Axis::Rows))?);
        if bottom < 2 || area.width < self.minimum(Axis::Columns) {
            return None;
        }
        Some(Self::Split {
            axis: Axis::Rows,
            share: u32::from(available - bottom) * SCALE / u32::from(available),
            first: Box::new(self.clone()),
            second: Box::new(Self::Leaf(id)),
        })
    }

    fn edge(&self, last: bool) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { first, second, .. } => {
                if last {
                    second.edge(true)
                } else {
                    first.edge(false)
                }
            }
        }
    }

    pub(super) fn close_neighbor(&self, at: PaneId) -> Option<PaneId> {
        let Self::Split { first, second, .. } = self else {
            return None;
        };
        if matches!(&**first, Self::Leaf(id) if *id == at) {
            Some(second.edge(false))
        } else if matches!(&**second, Self::Leaf(id) if *id == at) {
            Some(first.edge(true))
        } else {
            first
                .close_neighbor(at)
                .or_else(|| second.close_neighbor(at))
        }
    }

    pub(super) fn split(&mut self, at: PaneId, new: PaneId, axis: Axis, side: SplitSide) -> bool {
        match self {
            Self::Leaf(id) if *id == at => {
                let (first, second) = match side {
                    SplitSide::Before => (new, at),
                    SplitSide::After => (at, new),
                };
                *self = Self::join(axis, Self::Leaf(first), Self::Leaf(second));
                true
            }
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                first.split(at, new, axis, side) || second.split(at, new, axis, side)
            }
        }
    }

    /// Collapse the parent when its last child on one side is removed.
    pub(super) fn without(self, at: PaneId) -> Option<Self> {
        match self {
            Self::Leaf(id) => (id != at).then_some(self),
            Self::Split {
                axis,
                share,
                first,
                second,
            } => match (first.without(at), second.without(at)) {
                (Some(first), Some(second)) => Some(Self::Split {
                    axis,
                    share,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (Some(tree), None) | (None, Some(tree)) => Some(tree),
                (None, None) => None,
            },
        }
    }

    fn minimum(&self, along: Axis) -> u16 {
        match self {
            Self::Leaf(_) => match along {
                Axis::Columns => 4,
                Axis::Rows => 1,
            },
            Self::Split {
                axis,
                first,
                second,
                ..
            } if *axis == along => first.minimum(along) + second.minimum(along) + 1,
            Self::Split { first, second, .. } => first.minimum(along).max(second.minimum(along)),
        }
    }

    fn divisions(&self, along: Axis) -> u32 {
        match self {
            Self::Leaf(_) => 1,
            Self::Split {
                axis,
                first,
                second,
                ..
            } if *axis == along => first.divisions(along) + second.divisions(along),
            Self::Split { first, second, .. } => {
                first.divisions(along).max(second.divisions(along))
            }
        }
    }

    pub(super) fn fits(&self, area: PaneArea) -> bool {
        area.width >= self.minimum(Axis::Columns) && area.height >= self.minimum(Axis::Rows)
    }

    fn bounds(axis: Axis, area: PaneArea, first: &Self, second: &Self) -> (u16, u16, u16) {
        let available = area.span(axis) - 1;
        (
            available,
            first.minimum(axis),
            available - second.minimum(axis),
        )
    }

    fn size(share: u32, available: u16, min: u16, max: u16) -> u16 {
        ((share * u32::from(available) + SCALE / 2) / SCALE).clamp(u32::from(min), u32::from(max))
            as u16
    }

    pub(super) fn areas(&self, area: PaneArea, areas: &mut Vec<(PaneId, PaneArea)>) {
        match self {
            Self::Leaf(id) => areas.push((*id, area)),
            Self::Split {
                axis,
                share,
                first,
                second,
            } => {
                let (available, min, max) = Self::bounds(*axis, area, first, second);
                let (a, b) = area.divide(*axis, Self::size(*share, available, min, max));
                first.areas(a, areas);
                second.areas(b, areas);
            }
        }
    }

    pub(super) fn equalize(&mut self, area: Option<PaneArea>) {
        if let Self::Split {
            axis,
            share,
            first,
            second,
        } = self
        {
            let a = first.divisions(*axis);
            let b = second.divisions(*axis);
            let (left, right) = if let Some(area) = area {
                let (available, min, max) = Self::bounds(*axis, area, first, second);
                // Equalize the leaves, not the two subtrees. Each additional
                // division inside a subtree also needs a separator cell.
                let total = u64::from(a + b);
                let available_u = u64::from(available);
                let numerator = ((available_u + 2) * u64::from(a)).saturating_sub(total);
                let denominator = available_u * total;
                *share = ((numerator * u64::from(SCALE) + denominator / 2) / denominator) as u32;
                let (left, right) = area.divide(*axis, Self::size(*share, available, min, max));
                (Some(left), Some(right))
            } else {
                *share = (a * SCALE) / (a + b);
                (None, None)
            };
            first.equalize(left);
            second.equalize(right);
        }
    }

    pub(super) fn resize(
        &mut self,
        area: PaneArea,
        point: PaneArea,
        wanted: Axis,
        delta: i32,
    ) -> bool {
        let Self::Split {
            axis,
            share,
            first,
            second,
        } = self
        else {
            return false;
        };
        let (available, min, max) = Self::bounds(*axis, area, first, second);
        let size = Self::size(*share, available, min, max);
        let (a, b) = area.divide(*axis, size);
        let in_first = match axis {
            Axis::Columns => point.x < b.x,
            Axis::Rows => point.y < b.y,
        };
        let changed = if in_first {
            first.resize(a, point, wanted, delta)
        } else {
            second.resize(b, point, wanted, delta)
        };
        if changed || wanted != *axis {
            return changed;
        }
        let adjusted = (i32::from(size) + if in_first { delta } else { -delta })
            .clamp(i32::from(min), i32::from(max)) as u32;
        if adjusted == u32::from(size) {
            return false;
        }
        *share = (adjusted * SCALE + u32::from(available) / 2) / u32::from(available);
        true
    }
}

pub(super) fn neighbor(
    areas: &[(PaneId, PaneArea)],
    at: PaneId,
    direction: Direction,
    row: usize,
    column: usize,
) -> Option<PaneId> {
    let &(_, current) = areas.iter().find(|(id, _)| *id == at)?;
    let horizontal = matches!(direction, Direction::Left | Direction::Right);
    let (origin, end, cross, cross_end, cursor) = if horizontal {
        (
            current.x,
            current.x + current.width,
            current.y,
            current.y + current.height,
            current.y + row.min(usize::from(current.height.saturating_sub(1))) as u16,
        )
    } else {
        (
            current.y,
            current.y + current.height,
            current.x,
            current.x + current.width,
            current.x + column.min(usize::from(current.width.saturating_sub(1))) as u16,
        )
    };
    let forward = matches!(direction, Direction::Down | Direction::Right);
    areas
        .iter()
        .filter_map(|&(id, area)| {
            if id == at {
                return None;
            }
            let (lo, hi, side, edge) = if horizontal {
                (area.x, area.x + area.width, area.y, area.y + area.height)
            } else {
                (area.y, area.y + area.height, area.x, area.x + area.width)
            };
            let overlap = cross_end.min(edge).saturating_sub(cross.max(side));
            if overlap == 0 {
                return None;
            }
            let distance = if forward {
                lo.checked_sub(end)
            } else {
                origin.checked_sub(hi)
            }?;
            let misses = side
                .saturating_sub(cursor)
                .max(cursor.saturating_sub(edge - 1));
            Some(((distance, misses, std::cmp::Reverse(overlap)), id))
        })
        .min_by_key(|&(key, _)| key)
        .map(|(_, id)| id)
}

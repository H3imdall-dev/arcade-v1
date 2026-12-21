//! A block map's picture: dogemap-mondrian/1 (the Dogemaps spec's block picture, docs/extensions/block-mondrian.md in
//! github.com/jonheaven/dogemaps, MIT). Each transaction of the block is a square, in block order (coinbase first),
//! sized by what its outputs total (`ceil(log10(value)) - 5`, at least 1), packed with the Mondrian slot packer of
//! bitfeed's TxMondrianPoolScene (github.com/bitfeed-project/bitfeed, MIT, (c) 2021 Mononaut) as Bitcoin's bitmap
//! pictures are. Same block, same picture, wherever it is drawn: integer arithmetic only, an SVG of integers.
//! Nothing here decides who holds a map (maps.rs does); it is only what one looks like.

pub const VERSION: &str = "dogemap-mondrian/1";
pub const BACKGROUND: &str = "#000000";

/// The squares' colour on a chain (its key): Dogecoin gold, Pepecoin green, the others their own; testnets as theirs.
pub fn colour(chain: &str) -> &'static str {
    match chain.trim_end_matches("test").trim_end_matches("reg") {
        "pep" => "#3EA94B",
        "dgb" => "#0066CC",
        "ltc" => "#345D9D",
        "btc" => "#F7931A",
        _ => "#C2A633",
    }
}

/// A square's side in grid units for a transaction whose outputs total `value` (koinu, satoshis...).
pub fn square_size(value: u128) -> u64 {
    if value <= 100_000 {
        return 1;
    }
    // ceil(log10(v)) for v > 1 is the number of decimal digits of v - 1.
    let digits = (value - 1).to_string().len() as u64;
    digits.saturating_sub(5).max(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Square {
    pub x: u64,
    pub y: u64,
    pub r: u64,
}

#[derive(Clone, Copy)]
struct Slot {
    x: u64,
    y: u64,
    r: u64,
}

#[derive(Default)]
struct Row {
    /// By x.
    slots: Vec<Slot>,
}

impl Row {
    fn idx(&self, x: u64) -> Option<usize> {
        self.slots.iter().position(|s| s.x == x)
    }
    fn add(&mut self, s: Slot) {
        if s.r == 0 {
            return;
        }
        if let Some(i) = self.idx(s.x) {
            if s.r > self.slots[i].r {
                self.slots[i].r = s.r;
            }
            return;
        }
        let pos = self.slots.iter().position(|t| t.x > s.x).unwrap_or(self.slots.len());
        self.slots.insert(pos, s);
    }
    fn remove(&mut self, x: u64) {
        if let Some(i) = self.idx(x) {
            self.slots.remove(i);
        }
    }
}

struct Packer {
    width: u64,
    rows: Vec<Row>,
}

impl Packer {
    fn exists(&self, y: u64) -> bool {
        (y as usize) < self.rows.len()
    }
    fn add_row(&mut self) -> u64 {
        self.rows.push(Row::default());
        self.rows.len() as u64 - 1
    }
    fn row(&mut self, y: u64) -> &mut Row {
        &mut self.rows[y as usize]
    }

    fn fill(&mut self, slot_x: u64, slot_y: u64, slot_r: u64, size: u64) -> Square {
        let (sq_right, sq_top) = (slot_x + size, slot_y + size);
        if self.exists(slot_y) {
            self.row(slot_y).remove(slot_x);
        }
        for row_y in slot_y..sq_top {
            if self.exists(row_y) {
                let width = self.width;
                let row = self.row(row_y);
                let mut collisions = Vec::new();
                let mut max_excess = 0;
                for s in &row.slots {
                    let s_right = s.x + s.r;
                    if !(s_right <= slot_x || s.x >= sq_right) {
                        collisions.push(s.x);
                        max_excess = max_excess.max(s_right.saturating_sub(slot_x + slot_r));
                    }
                }
                let rhs_r = slot_r.saturating_sub(size) + max_excess;
                if sq_right < width && row.idx(sq_right).is_none() && rhs_r > 0 {
                    row.add(Slot { x: sq_right, y: row_y, r: rhs_r });
                }
                for cx in collisions {
                    let new_r = slot_x.saturating_sub(cx);
                    if new_r > 0 {
                        if let Some(i) = row.idx(cx) {
                            row.slots[i].r = new_r;
                        }
                    } else {
                        row.remove(cx);
                    }
                }
            } else {
                self.add_row();
                let width = self.width;
                let row = self.row(row_y);
                if slot_x > 0 {
                    row.add(Slot { x: 0, y: row_y, r: slot_x });
                }
                if sq_right < width {
                    row.add(Slot { x: sq_right, y: row_y, r: width - sq_right });
                }
            }
        }
        for row_y in slot_y.saturating_sub(size)..slot_y {
            if !self.exists(row_y) {
                continue;
            }
            let adjust: Vec<(u64, u64)> =
                self.rows[row_y as usize].slots.iter().filter(|s| s.x < sq_right && s.x + s.r > slot_x && s.y + s.r >= slot_y).map(|s| (s.x, s.r)).collect();
            for (sx, old_r) in adjust {
                let new_r = slot_y.saturating_sub(row_y);
                if new_r > 0 {
                    if let Some(i) = self.rows[row_y as usize].idx(sx) {
                        self.rows[row_y as usize].slots[i].r = new_r;
                    }
                    let (mut rem_x, mut rem_y, mut rem_w, mut rem_h) = (sx + new_r, row_y, old_r.saturating_sub(new_r), new_r);
                    while rem_w > 0 && rem_h > 0 {
                        while !self.exists(rem_y) {
                            self.add_row();
                        }
                        if rem_w <= rem_h {
                            self.row(rem_y).add(Slot { x: rem_x, y: rem_y, r: rem_w });
                            rem_y += rem_w;
                            rem_h = rem_h.saturating_sub(rem_w);
                        } else {
                            self.row(rem_y).add(Slot { x: rem_x, y: rem_y, r: rem_h });
                            rem_x += rem_h;
                            rem_w = rem_w.saturating_sub(rem_h);
                        }
                    }
                } else {
                    self.row(row_y).remove(sx);
                }
            }
        }
        Square { x: slot_x, y: slot_y, r: size }
    }

    fn place(&mut self, size: u64) -> Square {
        for y in 0..self.rows.len() {
            if let Some(s) = self.rows[y].slots.iter().find(|s| s.r >= size).copied() {
                return self.fill(s.x, s.y, s.r, size);
            }
        }
        let y = self.add_row();
        let width = self.width;
        self.row(y).add(Slot { x: 0, y, r: width });
        self.fill(0, y, width, size)
    }
}

/// The smallest r with r * r >= n (1 for n <= 1).
fn isqrt_ceil(n: u64) -> u64 {
    if n <= 1 {
        return 1;
    }
    let mut r = (n as f64).sqrt() as u64;
    while r * r > n {
        r -= 1;
    }
    while r * r < n {
        r += 1;
    }
    r
}

pub struct Layout {
    pub width: u64,
    pub content_w: u64,
    pub content_h: u64,
    pub squares: Vec<Square>,
}

/// The squares of a block whose transactions' outputs total `values`, in block order.
pub fn layout(values: &[u128]) -> Layout {
    let sizes: Vec<u64> = values.iter().map(|v| square_size(*v)).collect();
    let width = isqrt_ceil(sizes.iter().map(|s| s * s).sum());
    let mut p = Packer { width, rows: Vec::new() };
    let mut squares: Vec<Square> = sizes.iter().map(|s| p.place(*s)).collect();
    if squares.is_empty() {
        squares.push(Square { x: 0, y: 0, r: 1 });
    }
    let content_w = squares.iter().map(|q| q.x + q.r).max().unwrap_or(1);
    let content_h = squares.iter().map(|q| q.y + q.r).max().unwrap_or(1);
    Layout { width, content_w, content_h, squares }
}

/// The picture as SVG, `px` pixels square: quarter grid units, so every number is an integer (a cell is 4, a square
/// of side r is drawn 4r - 2), (4E - 2) units square for E the larger side, centred across and from the top.
pub fn svg(l: &Layout, background: &str, square: &str, px: u32) -> String {
    use std::fmt::Write;
    let e = l.content_w.max(l.content_h);
    let s = 4 * e - 2;
    let ox = 2 * (e - l.content_w);
    let mut out = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {s} {s}" width="{px}" height="{px}" shape-rendering="crispEdges"><rect width="{s}" height="{s}" fill="{background}"/><g fill="{square}">"#
    );
    for q in &l.squares {
        let w = 4 * q.r - 2;
        let _ = write!(out, r#"<rect x="{}" y="{}" width="{w}" height="{w}"/>"#, ox + 4 * q.x, 4 * q.y);
    }
    out.push_str("</g></svg>");
    out
}

/// A block's picture on `chain`, 576 pixels square, its squares in the chain's colour.
pub fn picture(chain: &str, values: &[u128]) -> String {
    svg(&layout(values), BACKGROUND, colour(chain), 576)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The spec's own vectors (reference/dogemap-mondrian.test.mjs, worked out by hand from the packer rules).
    #[test]
    fn square_sizes() {
        let cases: [(u128, u64); 12] = [
            (0, 1),
            (1, 1),
            (100_000, 1),
            (100_001, 1),
            (1_000_000, 1),
            (1_000_001, 2),
            (100_000_000, 3),
            (100_000_001, 4),
            (5_000_000_000, 5),
            (1_000_000_000_000, 7),
            (10u128.pow(18), 13),
            (10u128.pow(18) + 1, 14),
        ];
        for (v, want) in cases {
            assert_eq!(square_size(v), want, "{v}");
        }
    }

    #[test]
    fn one_transaction_fills_the_picture() {
        let l = layout(&[1_000_000_000_000]);
        assert_eq!((l.width, l.content_w, l.content_h), (7, 7, 7));
        assert_eq!(l.squares, [Square { x: 0, y: 0, r: 7 }]);
        assert_eq!(
            picture("doge", &[1_000_000_000_000]),
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 26 26" width="576" height="576" shape-rendering="crispEdges"><rect width="26" height="26" fill="#000000"/><g fill="#C2A633"><rect x="0" y="0" width="26" height="26"/></g></svg>"##
        );
    }

    #[test]
    fn a_five_then_a_three_under_it_centred() {
        let l = layout(&[5_000_000_000, 100_000_000]);
        assert_eq!(l.width, 6);
        assert_eq!(l.squares, [Square { x: 0, y: 0, r: 5 }, Square { x: 0, y: 5, r: 3 }]);
        assert_eq!((l.content_w, l.content_h), (5, 8));
        assert_eq!(
            svg(&l, BACKGROUND, "#C2A633", 576),
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 30 30" width="576" height="576" shape-rendering="crispEdges"><rect width="30" height="30" fill="#000000"/><g fill="#C2A633"><rect x="6" y="0" width="18" height="18"/><rect x="6" y="20" width="10" height="10"/></g></svg>"##
        );
    }

    #[test]
    fn small_ones_stack_beside_a_three() {
        let l = layout(&[100_000_000, 50_000, 100_000, 1_000_000]);
        assert_eq!(l.width, 4);
        assert_eq!(l.squares, [Square { x: 0, y: 0, r: 3 }, Square { x: 3, y: 0, r: 1 }, Square { x: 3, y: 1, r: 1 }, Square { x: 3, y: 2, r: 1 }]);
        assert_eq!(
            svg(&l, "#111111", "#C2A633", 288),
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 14 14" width="288" height="288" shape-rendering="crispEdges"><rect width="14" height="14" fill="#111111"/><g fill="#C2A633"><rect x="0" y="0" width="10" height="10"/><rect x="12" y="0" width="2" height="2"/><rect x="12" y="4" width="2" height="2"/><rect x="12" y="8" width="2" height="2"/></g></svg>"##
        );
    }

    #[test]
    fn same_every_time_and_inside_the_width() {
        let mut x: u64 = 987_654_321;
        let vals: Vec<u128> = (0..400)
            .map(|_| {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                (x % 10u64.pow(4 + (x % 9) as u32)) as u128
            })
            .collect();
        let a = layout(&vals);
        assert_eq!(a.squares.len(), 400);
        assert_eq!(layout(&vals).squares, a.squares);
        assert!(a.squares.iter().all(|q| q.x + q.r <= a.width));
        // No two squares overlap.
        for (i, p) in a.squares.iter().enumerate() {
            for q in &a.squares[i + 1..] {
                assert!(p.x + p.r <= q.x || q.x + q.r <= p.x || p.y + p.r <= q.y || q.y + q.r <= p.y, "{p:?} {q:?}");
            }
        }
    }

    #[test]
    fn colours_by_chain() {
        assert_eq!(colour("doge"), "#C2A633");
        assert_eq!(colour("dogetest"), "#C2A633");
        assert_eq!(colour("pep"), "#3EA94B");
        assert_eq!(colour("peptest"), "#3EA94B");
    }
}

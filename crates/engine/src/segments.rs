//! Which connection downloads which part of a file.
//!
//! The pieces always cover the whole file without gaps or overlaps, whatever
//! happens to the connections.

/// End of a file whose size the server didn't give.
const UNKNOWN: u64 = u64::MAX;

/// Pieces smaller than this are never split.
pub const MIN_SPLIT: u64 = 1024 * 1024;

/// One piece as stored in the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Saved {
    pub start: u64,
    /// First byte after the piece, or `None` if the size isn't known.
    pub end: Option<u64>,
    /// Bytes safely written, counted from `start`.
    pub written: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    /// Nobody works on it.
    None,
    /// A connection was asked for, but hasn't sent anything yet.
    Connecting,
    /// Data is coming in from an answer that ends at `reach`.
    Streaming { reach: u64 },
    /// Another connection took it over. No longer part of the file.
    Gone,
}

#[derive(Clone, Copy, Debug)]
struct Piece {
    start: u64,
    end: u64,
    /// Next byte to hand out for writing.
    claimed: u64,
    /// Next byte to write; everything before it is in the file.
    written: u64,
    owner: Owner,
}

impl Piece {
    fn left(&self) -> u64 {
        self.end - self.claimed
    }

    fn untouched(&self) -> bool {
        self.claimed == self.start
    }
}

#[derive(Debug)]
pub struct Segments {
    pieces: Vec<Piece>,
}

impl Segments {
    pub fn new(size: Option<u64>) -> Self {
        Self::load(&[Saved {
            start: 0,
            end: size,
            written: 0,
        }])
        .expect("one piece always fits together")
    }

    /// Restores saved pieces. Returns `None` if they don't fit together.
    pub fn load(saved: &[Saved]) -> Option<Self> {
        let mut pieces: Vec<Piece> = Vec::with_capacity(saved.len());
        for part in saved {
            let end = part.end.unwrap_or(UNKNOWN);
            let written = part.start.checked_add(part.written)?;
            let expected = pieces.last().map_or(0, |piece| piece.end);
            if part.start != expected || part.start > end || written > end {
                return None;
            }
            pieces.push(Piece {
                start: part.start,
                end,
                claimed: written,
                written,
                owner: Owner::None,
            });
        }
        (!pieces.is_empty()).then_some(Self { pieces })
    }

    /// The pieces in file order, with finished neighbours joined.
    pub fn save(&self) -> Vec<Saved> {
        let mut live: Vec<_> = self.live().copied().collect();
        live.sort_by_key(|piece| (piece.start, piece.end));
        let mut saved: Vec<Saved> = Vec::with_capacity(live.len());
        for piece in live {
            let end = (piece.end != UNKNOWN).then_some(piece.end);
            let written = piece.written - piece.start;
            match saved.last_mut() {
                Some(last) if last.end == Some(last.start + last.written) => {
                    last.end = end;
                    last.written += written;
                }
                _ => saved.push(Saved {
                    start: piece.start,
                    end,
                    written,
                }),
            }
        }
        saved
    }

    fn live(&self) -> impl Iterator<Item = &Piece> {
        self.pieces
            .iter()
            .filter(|piece| piece.owner != Owner::Gone)
    }

    pub fn written(&self) -> u64 {
        self.live().map(|piece| piece.written - piece.start).sum()
    }

    pub fn complete(&self) -> bool {
        self.live().all(|piece| piece.written == piece.end)
    }

    /// Gives a new connection something to do: a piece nobody works on, or else
    /// half of the largest remaining one if `split` allows it.
    pub fn assign(&mut self, split: bool) -> Option<usize> {
        let free = |piece: &Piece| piece.owner == Owner::None && piece.left() > 0;
        if let Some(index) = self.pieces.iter().position(free) {
            self.pieces[index].owner = Owner::Connecting;
            return Some(index);
        }
        if !split {
            return None;
        }
        let largest = self
            .pieces
            .iter_mut()
            .filter(|piece| piece.owner != Owner::Gone && piece.end != UNKNOWN)
            .max_by_key(|piece| piece.left())
            .filter(|piece| piece.left() >= MIN_SPLIT)?;
        let middle = largest.claimed + largest.left().div_ceil(2);
        let new = Piece {
            start: middle,
            end: largest.end,
            claimed: middle,
            written: middle,
            owner: Owner::Connecting,
        };
        largest.end = middle;
        self.pieces.push(new);
        Some(self.pieces.len() - 1)
    }

    /// First and last-plus-one byte to ask the server for.
    pub fn range(&self, index: usize) -> (u64, Option<u64>) {
        let piece = &self.pieces[index];
        (piece.claimed, (piece.end != UNKNOWN).then_some(piece.end))
    }

    /// The server started answering, up to `reach`. Returns false if another
    /// connection has taken the piece over in the meantime.
    pub fn begin(&mut self, index: usize, reach: Option<u64>) -> bool {
        let piece = &mut self.pieces[index];
        if piece.owner == Owner::Gone {
            return false;
        }
        piece.owner = Owner::Streaming {
            reach: reach.unwrap_or(UNKNOWN),
        };
        true
    }

    /// Asks to write `amount` bytes. Returns where, and how many are still wanted.
    ///
    /// A connection that reaches the end of its piece continues into the next
    /// one if nobody has started on that. This way, a server that allows only
    /// one request still sends the whole file.
    pub fn claim(&mut self, index: usize, amount: u64) -> (u64, u64) {
        while self.pieces[index].left() < amount && self.take_over_next(index) {}
        let piece = &mut self.pieces[index];
        let offset = piece.claimed;
        let allowed = amount.min(piece.left());
        piece.claimed += allowed;
        (offset, allowed)
    }

    fn take_over_next(&mut self, index: usize) -> bool {
        let piece = self.pieces[index];
        let Owner::Streaming { reach } = piece.owner else {
            return false;
        };
        let next = self.pieces.iter_mut().find(|next| {
            next.start == piece.end
                && next.end > next.start
                && next.end <= reach
                && next.untouched()
                && matches!(next.owner, Owner::None | Owner::Connecting)
        });
        let Some(next) = next else {
            return false;
        };
        next.owner = Owner::Gone;
        let end = next.end;
        self.pieces[index].end = end;
        true
    }

    /// The claimed bytes are in the file.
    pub fn commit(&mut self, index: usize) {
        self.pieces[index].written = self.pieces[index].claimed;
    }

    /// Whether the connection should keep going after its last write.
    pub fn wants_more(&mut self, index: usize) -> bool {
        self.pieces[index].left() > 0 || self.take_over_next(index)
    }

    /// Whether the answer ended where the server said it would.
    pub fn at_reach(&self, index: usize) -> bool {
        let piece = &self.pieces[index];
        matches!(piece.owner, Owner::Streaming { reach } if reach == piece.written)
    }

    /// Whether `buffered` more bytes would finish the piece.
    pub fn reaches_end(&self, index: usize, buffered: u64) -> bool {
        self.pieces[index].left() <= buffered
    }

    /// The connection stopped. Claimed bytes that weren't written are lost.
    pub fn release(&mut self, index: usize) {
        let piece = &mut self.pieces[index];
        piece.claimed = piece.written;
        if piece.owner != Owner::Gone {
            piece.owner = Owner::None;
        }
    }

    /// The body ended and the size wasn't known before. Returns the size.
    pub fn end_here(&mut self, index: usize) -> u64 {
        let piece = &mut self.pieces[index];
        piece.end = piece.written;
        piece.end
    }

    /// Whether any connection is receiving data.
    pub fn streaming(&self) -> bool {
        self.pieces
            .iter()
            .any(|piece| matches!(piece.owner, Owner::Streaming { .. }))
    }

    pub fn size_is_known(&self, index: usize) -> bool {
        self.pieces[index].end != UNKNOWN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn stream(segments: &mut Segments, split: bool) -> usize {
        let index = segments.assign(split).unwrap();
        let (_, end) = segments.range(index);
        assert!(segments.begin(index, end));
        index
    }

    fn write(segments: &mut Segments, index: usize, amount: u64) -> u64 {
        let (_, allowed) = segments.claim(index, amount);
        segments.commit(index);
        allowed
    }

    #[test]
    fn new_connections_take_half_of_the_largest_piece() {
        let mut segments = Segments::new(Some(16 * MIB));
        stream(&mut segments, true);
        for _ in 0..3 {
            stream(&mut segments, true);
        }
        let starts: Vec<_> = segments.save().iter().map(|s| s.start / MIB).collect();
        assert_eq!(starts, [0, 4, 8, 12]);
    }

    #[test]
    fn small_pieces_stay_whole() {
        let mut segments = Segments::new(Some(MIB - 1));
        stream(&mut segments, true);
        assert_eq!(segments.assign(true), None);

        let mut segments = Segments::new(Some(16 * MIB));
        stream(&mut segments, true);
        assert_eq!(segments.assign(false), None);
    }

    #[test]
    fn unknown_sizes_are_never_split() {
        let mut segments = Segments::new(None);
        let index = stream(&mut segments, true);
        assert_eq!(segments.assign(true), None);
        assert_eq!(write(&mut segments, index, 500), 500);
        assert!(!segments.complete());
        assert_eq!(segments.end_here(index), 500);
        assert!(segments.complete());
    }

    #[test]
    fn a_connection_stops_where_the_next_piece_has_started() {
        let mut segments = Segments::new(Some(4 * MIB));
        let first = stream(&mut segments, true);
        let second = stream(&mut segments, true);
        assert_eq!(write(&mut segments, first, 3 * MIB), 2 * MIB);
        assert_eq!(write(&mut segments, second, 3 * MIB), 2 * MIB);
        assert!(segments.complete());
        // Finished neighbours are stored as one piece.
        let whole = Saved {
            start: 0,
            end: Some(4 * MIB),
            written: 4 * MIB,
        };
        assert_eq!(segments.save(), [whole]);
    }

    #[test]
    fn a_connection_continues_into_pieces_nobody_started() {
        let mut segments = Segments::new(Some(16 * MIB));
        let first = stream(&mut segments, true);
        let slow = segments.assign(true).unwrap();
        let refused = segments.assign(true).unwrap();
        segments.release(refused);
        assert_eq!(write(&mut segments, first, 16 * MIB), 16 * MIB);
        assert!(segments.complete());
        // The slow one finally connects and has nothing left to do.
        assert!(!segments.begin(slow, Some(16 * MIB)));
        segments.release(slow);
        assert_eq!(segments.written(), 16 * MIB);
    }

    #[test]
    fn a_connection_never_continues_past_its_answer() {
        let mut segments = Segments::new(Some(16 * MIB));
        let first = segments.assign(true).unwrap();
        segments.begin(first, Some(8 * MIB));
        segments.assign(true).unwrap();
        assert_eq!(write(&mut segments, first, 16 * MIB), 8 * MIB);
    }

    #[test]
    fn lost_writes_are_not_counted() {
        let mut segments = Segments::new(Some(MIB));
        let index = stream(&mut segments, true);
        write(&mut segments, index, 1000);
        segments.claim(index, 500);
        assert_eq!(segments.save()[0].written, 1000);
        segments.release(index);
        assert_eq!(segments.range(index).0, 1000);
    }

    #[test]
    fn damaged_records_are_refused() {
        let piece = |start, end, written| Saved {
            start,
            end: Some(end),
            written,
        };
        assert!(Segments::load(&[]).is_none());
        assert!(Segments::load(&[piece(1, 10, 0)]).is_none());
        assert!(Segments::load(&[piece(0, 10, 11)]).is_none());
        assert!(Segments::load(&[piece(0, 10, 0), piece(11, 20, 0)]).is_none());
        assert!(Segments::load(&[piece(0, 10, 0), piece(9, 20, 0)]).is_none());
        assert!(Segments::load(&[piece(0, 0, 0)]).unwrap().complete());
    }

    /// Runs random connections and checks that no byte is missed or written twice.
    #[test]
    fn random_connections_cover_every_byte_once() {
        for seed in 0..300 {
            let mut random = fastrand::Rng::with_seed(seed);
            let size = random.u64(1..12 * MIB);
            let mut segments = Segments::new(Some(size));
            let mut written: Vec<(u64, u64)> = Vec::new();
            let mut working: Vec<(usize, bool)> = Vec::new();
            for _ in 0..100_000 {
                if segments.complete() {
                    break;
                }
                if working.len() < 8 && random.u8(..) < 60 {
                    working.extend(segments.assign(true).map(|index| (index, false)));
                }
                if working.is_empty() {
                    continue;
                }
                let at = random.usize(..working.len());
                let (index, streaming) = working[at];
                if random.u8(..) < 10 {
                    segments.release(index);
                    working.swap_remove(at);
                } else if !streaming {
                    let (_, end) = segments.range(index);
                    if segments.begin(index, end) {
                        working[at].1 = true;
                    } else {
                        segments.release(index);
                        working.swap_remove(at);
                    }
                } else {
                    let amount = random.u64(1..300_000);
                    let (offset, allowed) = segments.claim(index, amount);
                    let failed = random.u8(..) < 10;
                    if !failed {
                        segments.commit(index);
                        written.push((offset, offset + allowed));
                    }
                    if failed || allowed < amount || random.u8(..) < 5 {
                        segments.release(index);
                        working.swap_remove(at);
                    } else if segments.range(index).0 != offset + allowed {
                        unreachable!("claims move forward");
                    }
                }
                let saved = segments.save();
                assert!(Segments::load(&saved).is_some(), "seed {seed}: {saved:?}");
            }
            assert!(segments.complete(), "seed {seed} never finished");
            written.sort_unstable();
            let mut covered = 0;
            for (start, end) in written {
                assert_eq!(start, covered, "seed {seed}: gap or overlap");
                covered = end;
            }
            assert_eq!(covered, size, "seed {seed}");
        }
    }
}

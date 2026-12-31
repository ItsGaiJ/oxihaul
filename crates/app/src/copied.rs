//! Counts the links that were copied, for the tray icon. They stay in memory.

use std::collections::HashSet;

use oxihaul_grabber::Finder;

/// More than anyone copies before looking at them.
const MOST: usize = 1000;
/// A longer text is rather a document than a list of links.
const LONGEST: usize = 1 << 20;

#[derive(Debug, Default)]
pub struct Copied {
    links: Vec<String>,
    known: HashSet<String>,
}

impl Copied {
    /// Adds the links in a text. Returns whether there were new ones.
    pub fn add(&mut self, text: &str) -> bool {
        if text.len() > LONGEST {
            return false;
        }
        let before = self.links.len();
        let mut finder = Finder::new();
        finder.text(text);
        for found in finder.finish() {
            let link = String::from(found.url);
            if self.links.len() < MOST && self.known.insert(link.clone()) {
                self.links.push(link);
            }
        }
        self.links.len() > before
    }

    pub fn count(&self) -> usize {
        self.links.len()
    }

    /// Gives all links, one on each line, and starts again.
    pub fn take(&mut self) -> String {
        self.known.clear();
        std::mem::take(&mut self.links).join("\n")
    }
}

/// The digits, three wide and five high. Each number holds one line.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

const RED: [u8; 4] = [0xC4, 0x2B, 0x1C, 0xFF];
const WHITE: [u8; 4] = [0xFF; 4];

/// Writes a number in the lower right corner of a square icon, up to 99. `pixels`
/// has four bytes for each: red, green, blue and how solid it is.
pub fn write_on(pixels: &mut [u8], side: usize, count: usize) {
    let digits: Vec<usize> = match count.min(99) {
        count if count < 10 => vec![count],
        count => vec![count / 10, count % 10],
    };
    // Icons are drawn at half their size or less, so every part is large.
    let dot = (side / 16).max(1);
    let (width, height) = ((digits.len() * 4 + 1) * dot, 7 * dot);
    let (left, top) = (side.saturating_sub(width), side.saturating_sub(height));
    let mut paint = |x: usize, y: usize, color: [u8; 4]| {
        let at = (y * side + x) * 4;
        if x < side
            && let Some(pixel) = pixels.get_mut(at..at + 4)
        {
            pixel.copy_from_slice(&color);
        }
    };
    for y in top..top + height {
        for x in left..left + width {
            paint(x, y, RED);
        }
    }
    for (place, digit) in digits.into_iter().enumerate() {
        for (line, bits) in DIGITS[digit].into_iter().enumerate() {
            for column in (0..3).filter(|column| bits >> (2 - column) & 1 == 1) {
                let x = left + (place * 4 + 1 + column) * dot;
                let y = top + (line + 1) * dot;
                for (dx, dy) in (0..dot).flat_map(|dx| (0..dot).map(move |dy| (dx, dy))) {
                    paint(x + dx, y + dy, WHITE);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_link_counts_once() {
        let mut copied = Copied::default();
        assert!(!copied.add("just some words"));
        assert!(copied.add("https://a.test/a.zip"));
        assert!(!copied.add(" https://a.test/a.zip#top"));
        assert!(copied.add("https://a.test/b, https://a.test/a.zip"));
        assert_eq!(copied.count(), 2);
        assert!(!copied.add(&"https://a.test/c ".repeat(100_000)));
        assert_eq!(copied.take(), "https://a.test/a.zip\nhttps://a.test/b");
        assert_eq!(copied.count(), 0);
        assert!(copied.add("https://a.test/a.zip"));
    }

    #[test]
    fn it_stops_somewhere() {
        let mut copied = Copied::default();
        let many = (0..MOST + 10).map(|number| format!("http://a.test/{number}\n"));
        copied.add(&many.collect::<String>());
        assert_eq!(copied.count(), MOST);
    }

    #[test]
    fn numbers_fit_on_the_icon() {
        for side in [1, 7, 16, 32, 64] {
            for count in [1, 9, 10, 99, 5000] {
                let mut pixels = vec![0; side * side * 4];
                write_on(&mut pixels, side, count);
                assert_eq!(pixels.len(), side * side * 4);
                if side >= 16 {
                    assert_eq!(pixels[..4], [0; 4], "the rest of the icon shows");
                    assert!(pixels.chunks(4).any(|pixel| pixel == WHITE));
                }
            }
        }
    }
}

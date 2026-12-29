//! SQLite keeps recent changes in a second file, the write-ahead log. In an iPhone backup both
//! have names that SQLite cannot connect, so phonehop puts them together itself, in memory.
//! See <https://www.sqlite.org/fileformat2.html#walformat>.

use std::collections::BTreeMap;

use crate::{Error, Result};

const HEADER: usize = 32;
const FRAME_HEADER: usize = 24;

fn at(bytes: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]])
}

/// The running checksum of a log. `big`: its numbers have their largest digit first.
fn sum(big: bool, bytes: &[u8], from: (u32, u32)) -> (u32, u32) {
    bytes.as_chunks::<8>().0.iter().fold(from, |(a, b), eight| {
        let word = |i: usize| match big {
            true => at(eight, i),
            false => at(eight, i).swap_bytes(),
        };
        let a = a.wrapping_add(word(0)).wrapping_add(b);
        (a, b.wrapping_add(word(4)).wrapping_add(a))
    })
}

/// Writes every finished change of the log into the database. What comes after the first frame
/// that is not whole counts for nothing, as in SQLite. `most`: the largest database to make.
pub fn merge(database: &mut Vec<u8>, log: &[u8], most: usize) -> Result<()> {
    if log.len() < HEADER {
        return Ok(());
    }
    let big = match at(log, 0) {
        0x377f_0682 => false,
        0x377f_0683 => true,
        _ => return Ok(()),
    };
    let page = at(log, 8) as usize;
    if !page.is_power_of_two() || !(512..=65_536).contains(&page) {
        return Ok(());
    }
    let mut check = sum(big, &log[..24], (0, 0));
    if check != (at(log, 24), at(log, 28)) {
        return Ok(());
    }
    let salts = &log[16..24];
    let mut open: Vec<(usize, &[u8])> = Vec::new();
    // Written at the end, once: a crafted log could shrink and grow the database at each change.
    let mut finished: BTreeMap<usize, &[u8]> = BTreeMap::new();
    let mut size = database.len();
    for frame in log[HEADER..].chunks_exact(FRAME_HEADER + page) {
        let (head, content) = frame.split_at(FRAME_HEADER);
        check = sum(big, content, sum(big, &head[..8], check));
        if &head[8..16] != salts || check != (at(head, 16), at(head, 20)) {
            break;
        }
        open.push((at(head, 0) as usize, content));
        // The last frame of a change says how many pages the database then has.
        let pages = at(head, 4) as usize;
        if pages == 0 {
            continue;
        }
        let claimed = pages.checked_mul(page).filter(|size| *size <= most);
        size = claimed.ok_or_else(|| {
            Error::Format(
                "a database of the iPhone backup is damaged: it claims to be larger than it can be"
                    .into(),
            )
        })?;
        finished.extend(open.drain(..));
    }
    database.resize(size, 0);
    for (number, content) in finished {
        let start = number.checked_sub(1).map(|n| n * page);
        let place = start.and_then(|s| database.get_mut(s..s + page));
        if let Some(place) = place {
            place.copy_from_slice(content);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log can claim any size. What it does with a real one is tested with the databases.
    #[test]
    fn a_log_that_claims_a_huge_database_is_refused() {
        let numbers = |all: &[u32]| {
            all.iter()
                .flat_map(|n| n.to_be_bytes())
                .collect::<Vec<u8>>()
        };
        let mut log = numbers(&[0x377f_0683, 3_007_000, 512, 0, 7, 7]);
        let check = sum(true, &log, (0, 0));
        log.extend(numbers(&[check.0, check.1]));
        let (head, page) = (numbers(&[1, 0x0040_0000]), [0u8; 512]);
        let end = sum(true, &page, sum(true, &head, check));
        log.extend([head, numbers(&[7, 7, end.0, end.1]), page.to_vec()].concat());
        let mut small = vec![0; 512];
        assert!(merge(&mut small, &log, 10_000).is_err());
        assert_eq!(small.len(), 512);
        log[4 + HEADER] ^= 1; // a wrong checksum: SQLite would not take it either
        assert!(merge(&mut small, &log, 10_000).is_ok());
    }

    const SALTS: [u32; 2] = [7, 7];

    /// A log of changed pages: the number of each, its content, how many pages the database has
    /// after it (0: the change goes on), and the salts.
    fn log_of(pages: &[(u32, u8, u32, [u32; 2])]) -> Vec<u8> {
        let numbers = |all: &[u32]| {
            let bytes = all.iter().flat_map(|n| n.to_be_bytes());
            bytes.collect::<Vec<u8>>()
        };
        let mut log = numbers(&[0x377f_0683, 3_007_000, 512, 0, SALTS[0], SALTS[1]]);
        let mut check = sum(true, &log, (0, 0));
        log.extend(numbers(&[check.0, check.1]));
        for (number, content, pages, salts) in pages {
            let (head, page) = (numbers(&[*number, *pages]), [*content; 512]);
            check = sum(true, &page, sum(true, &head, check));
            let rest = numbers(&[salts[0], salts[1], check.0, check.1]);
            log.extend([head, rest, page.to_vec()].concat());
        }
        log
    }

    /// The first byte of a database of one page after this log.
    fn merged(log: &[u8]) -> u8 {
        let mut database = vec![0x11; 512];
        merge(&mut database, log, 10_000).unwrap();
        database[0]
    }

    /// The iPhone was still writing when it was backed up.
    #[test]
    fn a_change_that_was_not_finished_counts_for_nothing() {
        let finished = (1, 0xbb, 1, SALTS);
        assert_eq!(merged(&log_of(&[finished])), 0xbb);
        assert_eq!(merged(&log_of(&[finished, (1, 0xcc, 0, SALTS)])), 0xbb);
        assert_eq!(merged(&log_of(&[(1, 0xcc, 0, SALTS)])), 0x11);
    }

    /// SQLite writes a new log over the old one: what is behind its end is of an older time.
    #[test]
    fn what_is_left_of_an_older_log_counts_for_nothing() {
        let (new, old) = ((1, 0xbb, 1, SALTS), (1, 0xcc, 1, [6, 7]));
        assert_eq!(merged(&log_of(&[new, old])), 0xbb);
        assert_eq!(merged(&log_of(&[old])), 0x11);
    }

    #[test]
    fn a_log_with_a_damaged_beginning_counts_for_nothing() {
        let mut log = log_of(&[(1, 0xbb, 1, SALTS)]);
        log[24] ^= 1; // the checksum itself: those of the pages stay right
        assert_eq!(merged(&log), 0x11);
    }

    /// "The last valid instance of page P that is followed by a commit frame" counts, whatever
    /// the size of the database was in between.
    #[test]
    fn a_page_survives_a_database_that_shrinks_and_grows() {
        let changes = [(3, 0xaa, 3), (1, 0xbb, 1), (1, 0xcc, 3)];
        let log = log_of(&changes.map(|(page, content, pages)| (page, content, pages, SALTS)));
        let mut database = vec![0x11; 2 * 512];
        merge(&mut database, &log, 10_000).unwrap();
        let first = |page: usize| database[page * 512];
        assert_eq!(database.len(), 3 * 512);
        assert_eq!([first(0), first(1), first(2)], [0xcc, 0x11, 0xaa]);
    }
}

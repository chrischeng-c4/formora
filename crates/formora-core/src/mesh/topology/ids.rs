//! The IDs of the elements of one kind. An ID is a number or a name. Numbers of
//! elements that follow each other are stored as one run.
use super::Domain;
use crate::scene::valid_id;

/// The largest number in an ID, so that JavaScript can also count them exactly.
pub const MAX_NUMBER: u64 = (1 << 53) - 1;
/// Added to the index of a name, where a run would have a number.
const NAME: u64 = 1 << 63;

/// Numbers sort before names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Id<'a> {
    Number(u64),
    Name(&'a str),
}

/// Places with consecutive numbers, or with consecutive names. It ends where the next one starts.
#[derive(Debug, Clone, Copy)]
struct Run {
    slot: u32,
    first: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Ids {
    /// The next new number. Never decreases.
    pub next: u64,
    /// Places, with those of removed elements.
    pub slots: u32,
    pub live: u32,
    runs: Vec<Run>,
    /// The runs of numbers, sorted by number.
    by_number: Vec<u32>,
    /// Names come only with a whole mesh. A new element gets a number.
    names: Vec<(Box<str>, u32)>,
    /// Positions in `names`, sorted by name.
    by_name: Vec<u32>,
}

/// The number of an ID in the form that this program writes.
pub fn parse_number(domain: Domain, text: &str) -> Option<u64> {
    let digits = text.strip_prefix(domain.prefix())?;
    let plain = (1..=16).contains(&digits.len())
        && digits.bytes().all(|c| c.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'));
    let number = plain.then(|| digits.parse().ok())??;
    (number <= MAX_NUMBER).then_some(number)
}

impl Ids {
    /// The numbers from 0.
    pub fn counted(count: usize) -> Self {
        let mut ids = Self::default();
        ids.add_numbers(0, count as u32);
        ids.next = count as u64;
        ids.by_number = (0..ids.runs.len() as u32).collect();
        ids
    }

    /// IDs that came from outside. `None` gets a new number, after all the others.
    pub fn from_texts<'a>(
        domain: Domain,
        texts: impl Iterator<Item = Option<&'a str>> + Clone,
    ) -> Result<Self, &'static str> {
        let mut ids = Self::default();
        let numbers = texts
            .clone()
            .flatten()
            .filter_map(|t| parse_number(domain, t));
        ids.next = numbers.max().map_or(0, |n| n + 1);
        for text in texts {
            match text.map(|t| (t, parse_number(domain, t))) {
                Some((_, Some(number))) => ids.add_numbers(number, 1),
                Some((name, None)) => ids.push_name(name),
                None if ids.next > MAX_NUMBER => return Err("no ID number is left"),
                None => {
                    ids.add_numbers(ids.next, 1);
                    ids.next += 1;
                }
            }
        }
        ids.sort()?;
        Ok(ids)
    }

    /// Call [`Ids::sort`] after the last one.
    pub fn add_numbers(&mut self, first: u64, count: u32) {
        self.add(first, count);
    }

    fn push_name(&mut self, name: &str) {
        let index = self.names.len() as u64;
        let slot = self.slots;
        self.names.push((name.into(), slot));
        self.add(NAME + index, 1);
    }

    /// Elements whose names follow with [`Ids::set_name`].
    pub fn reserve_names(&mut self, count: u32) {
        let index = self.names.len() as u64;
        let slots = self.slots..self.slots + count;
        self.names.extend(slots.map(|slot| ("".into(), slot)));
        self.add(NAME + index, count);
    }

    pub fn set_name(&mut self, index: usize, name: &str) {
        self.names[index].0 = name.into();
    }

    pub fn names(&self) -> usize {
        self.names.len()
    }

    fn add(&mut self, first: u64, count: u32) {
        let continues = |r: &Run| r.first + u64::from(self.slots - r.slot) == first;
        if count > 0 && !self.runs.last().is_some_and(continues) {
            let slot = self.slots;
            self.runs.push(Run { slot, first });
        }
        self.slots += count;
        self.live += count;
    }

    /// Prepares the search by ID. Fails when two elements have the same one.
    pub fn sort(&mut self) -> Result<(), &'static str> {
        let runs = &self.runs;
        self.by_number = (0..runs.len() as u32)
            .filter(|r| runs[*r as usize].first < NAME)
            .collect();
        self.by_number
            .sort_unstable_by_key(|r| runs[*r as usize].first);
        let names = &self.names;
        self.by_name = (0..names.len() as u32).collect();
        let already_sorted = names.windows(2).all(|pair| pair[0].0 < pair[1].0);
        if !already_sorted {
            self.by_name.sort_unstable_by_key(|n| &names[*n as usize].0);
        }
        let meet = |pair: &[u32]| {
            let [a, b] = [pair[0], pair[1]].map(|r| runs[r as usize]);
            a.first + u64::from(self.end(pair[0]) - a.slot) > b.first
        };
        let same = |pair: &[u32]| names[pair[0] as usize].0 == names[pair[1] as usize].0;
        if self.by_number.windows(2).any(meet)
            || (!already_sorted && self.by_name.windows(2).any(same))
        {
            return Err("two elements have the same ID");
        }
        Ok(())
    }

    /// The place after the last one of a run.
    fn end(&self, run: u32) -> u32 {
        self.runs
            .get(run as usize + 1)
            .map_or(self.slots, |r| r.slot)
    }

    /// An element with a new number. The caller has checked that one is left.
    pub fn push(&mut self) -> u32 {
        let (slot, runs) = (self.slots, self.runs.len());
        self.add_numbers(self.next, 1);
        if self.runs.len() > runs {
            // The number is larger than each one before it.
            self.by_number.push(runs as u32);
        }
        self.next += 1;
        slot
    }

    pub fn get(&self, slot: u32) -> Id<'_> {
        let run = self.runs[self.runs.partition_point(|r| r.slot <= slot) - 1];
        let value = run.first + u64::from(slot - run.slot);
        match value.checked_sub(NAME) {
            Some(name) => Id::Name(&self.names[name as usize].0),
            None => Id::Number(value),
        }
    }

    pub fn text(&self, domain: Domain, slot: u32) -> String {
        match self.get(slot) {
            Id::Number(number) => format!("{}{number}", domain.prefix()),
            Id::Name(name) => name.into(),
        }
    }

    /// The place of an ID. The element there can be gone.
    pub fn find(&self, domain: Domain, text: &str) -> Option<u32> {
        let Some(number) = parse_number(domain, text) else {
            let name = |n: &u32| &self.names[*n as usize];
            let found = self
                .by_name
                .binary_search_by(|n| (*name(n).0).cmp(text))
                .ok()?;
            return Some(name(&self.by_name[found]).1);
        };
        let first = |r: &u32| self.runs[*r as usize].first;
        let after = self.by_number.partition_point(|r| first(r) <= number);
        let run = self.by_number[after.checked_sub(1)?];
        let start = self.runs[run as usize].slot;
        let slot = u64::from(start) + (number - first(&run));
        (slot < u64::from(self.end(run))).then_some(slot as u32)
    }
}

/// A name that is not the text of a number.
pub fn is_name(domain: Domain, text: &str) -> bool {
    valid_id(text) && parse_number(domain, text).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_texts_handles_sorted_unsorted_and_duplicate_names() {
        let sorted = Ids::from_texts(
            Domain::Vertex,
            ["alpha", "beta", "gamma"].into_iter().map(Some),
        )
        .unwrap();
        assert_eq!(sorted.find(Domain::Vertex, "beta"), Some(1));

        let unsorted = Ids::from_texts(
            Domain::Vertex,
            ["gamma", "alpha", "beta"].into_iter().map(Some),
        )
        .unwrap();
        assert_eq!(unsorted.find(Domain::Vertex, "alpha"), Some(1));
        assert_eq!(unsorted.find(Domain::Vertex, "gamma"), Some(0));

        let dup = Ids::from_texts(
            Domain::Vertex,
            ["alpha", "beta", "alpha"].into_iter().map(Some),
        );
        assert_eq!(dup.unwrap_err(), "two elements have the same ID");
    }
}

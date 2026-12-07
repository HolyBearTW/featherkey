// Windows confirmed words: a two-to-four character word the user picked and sent whole three times is
// offered first for its reading. Kept apart from the upstream learning records in its own store, a
// `LearnStore` in the `confirmed` subfolder of the learning folder, so it shares that store's file
// protection and corruption handling while the upstream learning file stays as upstream writes it.
// A record under `NEWWORD` counts confirmations (weight 1 to 3); the reading's chosen word is one record
// under `GLOBAL`.
pub(crate) const CONFIRMED_DIR: &str = "confirmed";
pub(crate) const CONFIRMATIONS: u32 = 3;
/// At most this many counted words; the least recently used go first.
const CONFIRMED_CAP: usize = crate::learn::NEWWORD_CAP;

#[derive(Clone)]
struct ConfirmedEntry {
    word: String,
    count: u32,
    day: i64,
}

#[derive(Default)]
pub(crate) struct ConfirmedWords {
    entries: HashMap<Vec<String>, Vec<ConfirmedEntry>>,
    preferred: HashMap<Vec<String>, String>,
    store: Option<LearnStore>,
}

impl ConfirmedWords {
    /// Opens the store under `learning_dir`. A failure keeps the words in memory only, as upstream does
    /// without a learning store.
    pub(crate) fn open(&mut self, learning_dir: &Path) {
        self.entries.clear();
        self.preferred.clear();
        self.store = None;
        let Ok((store, records, _)) = LearnStore::open(&learning_dir.join(CONFIRMED_DIR)) else { return };
        for r in records {
            if r.context == NEWWORD {
                let count = (r.weight as u32).clamp(1, CONFIRMATIONS);
                self.entries.entry(r.reading).or_default().push(ConfirmedEntry { word: r.word, count, day: r.day });
            } else if r.context == crate::learn::GLOBAL {
                self.preferred.insert(r.reading, r.word);
            }
        }
        // A choice is kept only while its word stays confirmed or the lexicon has it; the latter is checked at use.
        self.store = Some(store);
    }

    pub(crate) fn clear(&mut self) -> Result<(), StoreError> {
        self.entries.clear();
        self.preferred.clear();
        self.store.as_ref().map_or(Ok(()), LearnStore::clear)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.preferred.is_empty()
    }

    fn entry(&self, reading: &[String], word: &str) -> Option<&ConfirmedEntry> {
        self.entries.get(reading)?.iter().find(|e| e.word == word)
    }

    pub(crate) fn has(&self, reading: &[String], word: &str) -> bool {
        self.entry(reading, word).is_some_and(|e| e.count >= CONFIRMATIONS)
    }

    /// Whether the user chose a word for this reading: a confirmed word, or a lexicon word picked after one.
    pub(crate) fn has_choice(&self, reading: &[String]) -> bool {
        self.preferred.contains_key(reading)
    }

    pub(crate) fn is_choice(&self, reading: &[String], word: &str) -> bool {
        self.preferred.get(reading).is_some_and(|w| w == word)
    }

    /// The reading's chosen word first, then its other confirmed words.
    pub(crate) fn candidates<'a>(&'a self, reading: &[String]) -> impl Iterator<Item = &'a str> + Clone + 'a {
        let preferred = self.preferred.get(reading).map(String::as_str);
        let confirmed = self.entries.get(reading).into_iter().flatten()
            .filter(|e| e.count >= CONFIRMATIONS).map(|e| e.word.as_str())
            .filter(move |w| Some(*w) != preferred);
        preferred.into_iter().chain(confirmed)
    }

    /// Every confirmed word with its reading, the chosen ones flagged.
    pub(crate) fn all(&self) -> impl Iterator<Item = (&[String], &str, bool)> + '_ {
        self.entries.iter().flat_map(move |(reading, entries)| entries.iter()
            .filter(|e| e.count >= CONFIRMATIONS)
            .map(move |e| (reading.as_slice(), e.word.as_str(), self.is_choice(reading, &e.word))))
    }

    /// One more confirmation of a word not yet chosen; the third makes it the reading's choice. True when the choice changed.
    pub(crate) fn confirm(&mut self, reading: &[String], word: &str, today: i64) -> bool {
        let list = self.entries.entry(reading.to_vec()).or_default();
        let count = match list.iter_mut().find(|e| e.word == word) {
            Some(e) => {
                e.count = (e.count + 1).min(CONFIRMATIONS);
                e.day = today;
                e.count
            }
            None => {
                list.push(ConfirmedEntry { word: word.to_string(), count: 1, day: today });
                1
            }
        };
        if count >= CONFIRMATIONS {
            return self.prefer(reading, word, today);
        }
        self.trim();
        self.save();
        false
    }

    /// Makes `word` the reading's choice. True when it was not already.
    pub(crate) fn prefer(&mut self, reading: &[String], word: &str, today: i64) -> bool {
        if self.is_choice(reading, word) { return false; }
        if let Some(e) = self.entries.get_mut(reading).and_then(|l| l.iter_mut().find(|e| e.word == word)) {
            e.day = today;
        }
        self.preferred.insert(reading.to_vec(), word.to_string());
        self.trim();
        self.save();
        true
    }

    pub(crate) fn forget(&mut self, reading: &[String], word: &str) {
        let mut changed = false;
        if let Some(list) = self.entries.get_mut(reading) {
            let before = list.len();
            list.retain(|e| e.word != word);
            changed = list.len() != before;
            if list.is_empty() { self.entries.remove(reading); }
        }
        if self.is_choice(reading, word) {
            self.preferred.remove(reading);
            changed = true;
        }
        if changed { self.save(); }
    }

    fn trim(&mut self) {
        let total: usize = self.entries.values().map(Vec::len).sum();
        if total <= CONFIRMED_CAP { return; }
        let mut all: Vec<(i64, u32, Vec<String>, String)> = self.entries.iter()
            .flat_map(|(r, l)| l.iter().map(move |e| (e.day, e.count, r.clone(), e.word.clone()))).collect();
        all.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        for (_, _, reading, word) in all.into_iter().take(total - CONFIRMED_CAP) {
            if let Some(list) = self.entries.get_mut(&reading) {
                list.retain(|e| e.word != word);
                if list.is_empty() { self.entries.remove(&reading); }
            }
            if self.is_choice(&reading, &word) { self.preferred.remove(&reading); }
        }
    }

    fn records(&self) -> Vec<Record> {
        let counted = self.entries.iter().flat_map(|(reading, list)| list.iter().map(move |e| Record {
            context: NEWWORD.to_string(), reading: reading.clone(), word: e.word.clone(), weight: f64::from(e.count), day: e.day,
        }));
        let chosen = self.preferred.iter().map(|(reading, word)| Record {
            context: crate::learn::GLOBAL.to_string(), reading: reading.clone(), word: word.clone(), weight: 1.0,
            day: self.entry(reading, word).map_or(0, |e| e.day),
        });
        counted.chain(chosen).collect()
    }

    fn save(&self) {
        if let Some(store) = &self.store {
            // A failed write keeps memory; the next change writes the whole file again.
            let _ = store.save(&self.records());
        }
    }
}

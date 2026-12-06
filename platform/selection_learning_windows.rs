// Windows selection learns are provisional until the composition is confirmed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WindowsEnter {
    None,
    Pick,
    Commit,
}

#[derive(Clone, Default)]
struct WindowsLearningPrefix {
    left: String,
    syls: Vec<String>,
    fixed: Vec<Fixed>,
    path: Vec<PathWord>,
    display: String,
}

impl WindowsLearningPrefix {
    fn append(&mut self, engine: &Engine, display: &str) {
        let offset = self.syls.len();
        self.fixed.extend(engine.fixed.iter().cloned().map(|mut f| {
            f.start += offset;
            f.end += offset;
            f
        }));
        self.syls.extend_from_slice(&engine.syls);
        self.path.extend_from_slice(&engine.path);
        self.display.push_str(display);
    }
}

impl Engine {
    pub fn key(&mut self, key: Key) -> Result<Output, EngineError> {
        let enter = if key.kind != KeyKind::Enter || key.modifiers != 0 || !self.windows_selection_learning {
            WindowsEnter::None
        } else if self.cands.is_some() || self.pred_sel.is_some() {
            WindowsEnter::Pick
        } else {
            WindowsEnter::Commit
        };
        let previous = std::mem::replace(&mut self.windows_enter, enter);
        let out = self.key_with_selection_learning(key);
        self.windows_enter = previous;
        out
    }

    fn restore_windows_selection(&mut self) -> bool {
        self.learner.windows_rollback_preview()
    }

    fn preview_windows_selection(&mut self) {
        if !self.windows_selection_learning || !self.learning || self.syls.is_empty() { return; }
        self.restore_windows_selection();
        self.learner.windows_begin_preview();
        self.learn_windows_composition(&self.display.clone(), false);
    }

    fn learn_windows_composition(&mut self, display: &str, confirm_words: bool) {
        let Some(mut whole) = self.windows_learning_prefix.clone() else {
            self.learn_commit_original(display, confirm_words);
            return;
        };
        whole.append(self, display);
        std::mem::swap(&mut self.left, &mut whole.left);
        std::mem::swap(&mut self.syls, &mut whole.syls);
        std::mem::swap(&mut self.fixed, &mut whole.fixed);
        std::mem::swap(&mut self.path, &mut whole.path);
        std::mem::swap(&mut self.display, &mut whole.display);
        self.learn_commit_original(&self.display.clone(), confirm_words);
        std::mem::swap(&mut self.left, &mut whole.left);
        std::mem::swap(&mut self.syls, &mut whole.syls);
        std::mem::swap(&mut self.fixed, &mut whole.fixed);
        std::mem::swap(&mut self.path, &mut whole.path);
        std::mem::swap(&mut self.display, &mut whole.display);
    }

    fn learn_commit(&mut self, display: &str) {
        if self.windows_partial_commit { return; }
        self.restore_windows_selection();
        self.learn_windows_composition(display, self.windows_enter == WindowsEnter::Commit);
    }

    fn confirm_enter_words(&mut self, display: &str, touched: &mut Vec<Record>, today: i64) {
        let selections = self.fixed.iter().filter(|f| f.entered && f.end == f.start + 1);
        if !selections.clone().any(|f| f.pre.as_ref().is_some_and(|pre| !pre.is_empty() && pre != &f.word)) {
            return;
        }
        let unknown = self.bit5_unknown();
        let mut display = display.chars();
        let written: Vec<_> = (0..self.syls.len()).map(|i| {
            if self.is_punct(i) {
                let _ = display.by_ref().take(self.token_width(i)).last();
                return None;
            }
            display.next().filter(|&c| !unknown[i] && is_han(c) && !NEWWORD_BREAK.contains(c))
        }).collect();
        let mut original = written.clone();
        let mut entered = vec![false; written.len()];
        for f in selections {
            if written[f.start].is_some() && is_single(&f.word) && f.word.chars().next() == written[f.start] {
                entered[f.start] = true;
                if let Some(pre) = f.pre.as_deref().filter(|pre| is_single(pre)) {
                    original[f.start] = pre.chars().next();
                }
            }
        }

        let mut words = Vec::new();
        for length in NEWWORD_MIN..=NEWWORD_MAX {
            for (start, span) in written.windows(length).enumerate() {
                let end = start + length;
                if &original[start..end] == span {
                    continue;
                }
                let Some(word) = span.iter().copied().collect::<Option<String>>() else { continue };
                if word.chars().all(|c| NEWWORD_DIGITS.contains(c)) {
                    continue;
                }
                let lexicon = self.lex.entries_with(&self.syls[start..end], self.colloq_on());
                if lexicon.iter().any(|&(w, _)| w == word)
                    || lexicon.iter().all(|&(_, score)| score <= NEWWORD_SHADOW)
                {
                    continue;
                }
                // A single re-pick can correct a dictionary word such as 原件 → 原鍵.
                // A run whose characters were all picked with Enter still counts.
                let previous = original[start..end].iter().copied().collect::<Option<String>>();
                let explicit = entered[start..end].iter().all(|&picked| picked)
                    && (start == 0 || !entered[start - 1])
                    && (end == entered.len() || !entered[end]);
                if explicit || lexicon.iter().any(|&(w, _)| Some(w) == previous.as_deref()) {
                    words.push((start, word));
                }
            }
        }
        // An entirely submitted short Han phrase can also be offered as one candidate.
        if !words.is_empty() && (NEWWORD_MIN..=NEWWORD_MAX).contains(&written.len()) {
            if let Some(phrase) = written.iter().copied().collect::<Option<String>>() {
                if !self.in_lexicon(&self.syls, &phrase) {
                    words.push((0, phrase));
                }
            }
        }
        let mut seen = HashSet::new();
        for (start, word) in &words {
            let reading = &self.syls[*start..*start + word.chars().count()];
            if seen.insert((reading, word.as_str())) {
                touched.extend(self.learner.confirm_candidate(reading, word, today));
            }
        }
    }

    fn choose(&mut self, idx: usize) -> Result<(), EngineError> {
        if self.restore_windows_selection() { self.refresh()?; }
        self.choose_without_selection_learning(idx)?;
        self.preview_windows_selection();
        Ok(())
    }

    fn confirmed_composition_defaults(&self) -> Vec<Fixed> {
        if !self.windows_selection_learning || !self.learning || self.paused || self.learner.is_empty() {
            return Vec::new();
        }
        let mut preferred = Vec::new();
        let cut = self.run_cut();
        let mut start = 0;
        while start + NEWWORD_MIN <= self.syls.len() {
            let max = NEWWORD_MAX.min(self.syls.len() - start);
            let found = (NEWWORD_MIN..=max).rev().find_map(|length| {
                let end = start + length;
                let word = self.learner.confirmed_candidates(&self.syls[start..end]).next()?;
                if cut.is_some_and(|i| start < i && i < end)
                    || self.fixed.iter().any(|f| f.start < end && start < f.end)
                {
                    return None;
                }
                Some((end, word))
            });
            if let Some((end, word)) = found {
                preferred.push(Fixed::frozen(start, end, word.to_string()));
                start = end;
            } else {
                start += 1;
            }
        }
        preferred
    }

    fn prefer_learned_prediction(&self, plan: &PredPlan, row: &mut Vec<Pred>, today: i64) {
        if !self.windows_selection_learning || !self.learning || self.paused || self.learner.is_empty() {
            return;
        }
        let general = plan.qs.iter().filter(|q| matches!(q.call, PCall::General(_)));
        let complete = general.clone()
            .filter(|q| q.units.len() >= NEWWORD_MIN && q.units.iter().all(|unit| unit.done));
        let exact = complete.clone()
            .filter(|q| q.units.len() <= NEWWORD_MAX)
            .filter_map(|q| {
                let reading = &self.syls[q.start..];
                self.learner.confirmed_candidates(reading).next()
                    .map(|word| (q, reading, word))
            })
            .min_by_key(|(q, _, _)| q.start);
        let confirmed = exact.or_else(|| {
            let queries = general.filter(|q| q.units.len() <= NEWWORD_MAX);
            queries.clone().next()?;
            // Confirmed new words are outside the model index. Use its reading compatibility for completions too.
            self.learner.records().iter()
                .filter(|r| r.context == crate::learn::ENTER_WORD
                    && r.weight >= crate::learn::ENTER_WORD_CONFIRMATIONS)
                .flat_map(|r| queries.clone()
                    .filter(move |q| q.max_chars.is_none_or(|limit| r.reading.len() <= limit)
                        && reading_matches_in(&q.units, &r.reading, q.mode))
                    .map(move |q| (q, r.reading.as_slice(), r.word.as_str())))
                .min_by_key(|(q, reading, _)| (q.start, reading.len()))
        });
        let preferred = confirmed.map(|(q, reading, word)| (q, reading, word, 0.0)).or_else(|| {
            // The regular row omits the text already on screen. Keep it selectable if this reading and context
            // match an ordinary learned choice, even when it did not make the model's candidate slice.
            complete.filter(|q| q.gate)
                .filter_map(|q| {
                    let reading = &self.syls[q.start..];
                    let weight = self.learned_weight(&q.key, None, reading, &q.shown, today);
                    (weight > 0.0).then_some((q, reading, q.shown.as_str(), weight))
                })
                .min_by_key(|(q, _, _, _)| q.start)
        });
        if let Some((query, reading, word, weight)) = preferred {
            row.retain(|item| item.word != word);
            row.insert(0, Pred {
                word: word.to_string(), reading: reading.to_vec(), start: query.start,
                key: query.key.clone(), weight,
            });
        }
    }

    fn apply_pred(&mut self, p: Pred) -> Result<Output, EngineError> {
        if self.restore_windows_selection() { self.refresh()?; }
        if self.mixed_input && !self.mixed_latin {
            // A selectable prediction consumes the unfinished phonetic suffix and its raw keys.
            self.mixed_raw.clear();
            self.mixed_shifted_end = 0;
        }
        let out = self.apply_pred_without_selection_learning(p)?;
        self.preview_windows_selection();
        Ok(out)
    }
}

#[cfg(test)]
mod windows_selection_learning_tests {
    use super::*;

    fn engine() -> Engine {
        // Learning uses the LM path, which the no-model decoder does not construct.
        static MODEL: std::sync::OnceLock<(Arc<Lexicon>, Arc<Lm>, Arc<CappedLexicon>)> = std::sync::OnceLock::new();
        let (lex, lm, capped) = MODEL.get_or_init(|| {
            let lex = Arc::new(Lexicon::parse("ㄈㄥ 風 -0.1\nㄈㄥ 楓 -2\nㄓ 之 -0.1\nㄍㄨˇ 谷 -0.1\nㄈㄥ-ㄓ-ㄍㄨˇ 風之谷 -7.041\n").unwrap());
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
            let lm = Arc::new(Lm::load(&root.join("data/lm/bigram.sjlm")).unwrap());
            let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &lm, None).unwrap());
            (lex, lm, capped)
        });
        let mut e = Engine::with_lexicon(lex.clone(), Layout::Standard);
        e.set_lm(lm.clone(), capped.clone());
        e.set_windows_input_options(1 << 21);
        e.set_candidate_anchor(true);
        e.set_prediction(false).unwrap();
        e.set_learning(true);
        e.set_today(Some(20_000));
        e
    }

    fn type_keys(e: &mut Engine, keys: &str) {
        for ch in keys.chars() { e.key(if ch == ' ' { Key::new(KeyKind::Space) } else { Key::ch(ch, 0) }).unwrap(); }
    }

    fn open_maple(e: &mut Engine) -> usize {
        e.key(Key::new(KeyKind::Home)).unwrap();
        e.key(Key::new(KeyKind::Down)).unwrap();
        e.cands.as_ref().unwrap().list.iter().position(|(w, _)| w == "楓").unwrap()
    }

    fn weight(e: &Engine) -> Option<f64> {
        e.learner.new_word_weight(&["ㄈㄥ".into(), "ㄓ".into(), "ㄍㄨˇ".into()], "楓之谷", 20_000)
    }

    #[test]
    fn one_symbol_choices_keep_canonical_readings_for_learning() {
        let lm = engine().lm.as_ref().unwrap().lm.clone();
        let lex = Arc::new(Lexicon::parse("ㄨㄛˇ 我 -1\nㄒㄧㄤˇ 想 -1\nㄒㄧㄠˇ 小 -2\nㄑㄩˋ 去 -1\n").unwrap());
        let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &lm, None).unwrap());
        for right in [false, true] {
            let mut e = Engine::with_lexicon(lex.clone(), Layout::Standard);
            e.set_lm(lm.clone(), capped.clone());
            e.set_windows_input_options(1 << 23);
            e.set_candidate_anchor(right);
            e.set_learning(true);
            e.set_today(Some(20_000));
            e.set_fuzzy(32).unwrap();
            // A single-character choice requires two Han characters of context.
            e.set_left_context("測試");
            type_keys(&mut e, "ji3vuo3fm4");
            e.key(Key::new(KeyKind::Home)).unwrap();
            e.key(Key::new(KeyKind::Right)).unwrap();
            if !right { e.key(Key::new(KeyKind::Right)).unwrap(); }
            let opened = e.key(Key::new(KeyKind::Down)).unwrap();
            let index = opened.candidates.iter().position(|word| word == "小").unwrap();
            e.pick(index).unwrap().unwrap();
            assert_eq!(e.syls, ["ㄨㄛˇ", "ㄒㄧㄠˇ", "ㄑㄩˋ"]);
            assert!(e.fixed.iter().any(|fixed| fixed.word == "小" && fixed.pre.as_deref() == Some("想")));
            e.key(Key::new(KeyKind::End)).unwrap();
            e.key(Key::new(KeyKind::Enter)).unwrap();
            let records: Vec<_> = e.learner.records().iter().map(|record| (&record.reading, &record.word)).collect();
            assert!(records.iter().any(|(_, word)| word.as_str() == "小"), "right={right} records={records:?}");
        }
    }

    #[test]
    fn number_enter_and_mouse_picks_learn_once_across_partial_enters() {
        for source in 0..3 {
            let mut e = engine();
            type_keys(&mut e, "z/ 5 ej3");
            let index = open_maple(&mut e);
            match source {
                0 => { e.key(Key::ch(char::from(b'1' + index as u8), 0)).unwrap(); }
                1 => {
                    for _ in 0..index { e.key(Key::new(KeyKind::Right)).unwrap(); }
                    e.key(Key::new(KeyKind::Enter)).unwrap();
                }
                _ => { e.pick(index).unwrap().unwrap(); }
            }
            assert_eq!(weight(&e), Some(1.0));
            let out = e.key(Key::new(KeyKind::Enter)).unwrap();
            assert_eq!((out.commit.as_str(), out.preedit.as_str()), ("楓", "之谷"));
            assert_eq!(weight(&e), Some(1.0));
            e.key(Key::new(KeyKind::End)).unwrap();
            assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "之谷");
            assert_eq!(weight(&e), Some(1.0));
        }
    }

    #[test]
    fn typing_after_a_single_character_pick_keeps_it_in_new_word_learning() {
        let mut e = engine();
        type_keys(&mut e, "z/ ");
        let index = open_maple(&mut e);
        e.pick(index).unwrap();
        type_keys(&mut e, "5 ej3");
        assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "楓之谷");
        assert_eq!(weight(&e), Some(1.0));
    }

    #[test]
    fn repicking_deleting_cancelling_and_disabling_learning_undo_the_preview() {
        for action in 0..4 {
            let mut e = engine();
            type_keys(&mut e, "z/ 5 ej3");
            let index = open_maple(&mut e);
            e.pick(index).unwrap();
            assert_eq!(weight(&e), Some(1.0));
            match action {
                0 => {
                    e.key(Key::new(KeyKind::Home)).unwrap();
                    e.key(Key::new(KeyKind::Down)).unwrap();
                    let index = e.cands.as_ref().unwrap().list.iter().position(|(w, n)| w == "風" && *n == 1).unwrap();
                    e.pick(index).unwrap();
                    e.key(Key::new(KeyKind::End)).unwrap();
                    e.key(Key::new(KeyKind::Enter)).unwrap();
                }
                1 => { e.key(Key::new(KeyKind::Backspace)).unwrap(); }
                2 => { e.key(Key::new(KeyKind::Enter)).unwrap(); e.reset(ResetMode::Discard); }
                _ => { e.set_learning(false); e.reset(ResetMode::Commit); }
            }
            assert_eq!(weight(&e), None, "action={action}");
        }
    }

    #[test]
    fn repeated_partial_commits_bound_the_learning_prefix_and_finalize_old_choices() {
        let mut e = engine();
        e.left = "這是".into();
        type_keys(&mut e, "z/ 5 ej3");
        let index = open_maple(&mut e);
        e.pick(index).unwrap();
        for _ in 0..MAX_SYLLABLES * 2 {
            e.key(Key::new(KeyKind::Home)).unwrap();
            e.key(Key::new(KeyKind::Right)).unwrap();
            e.key(Key::new(KeyKind::Enter)).unwrap();
            assert!(e.windows_learning_prefix.as_ref().map_or(0, |p| p.syls.len()) <= MAX_SYLLABLES);
            type_keys(&mut e, "5 ");
        }
        assert!(!e.learner.records().is_empty(), "already submitted choices must be finalized at the bound");
        e.reset(ResetMode::Discard);
        assert!(e.windows_learning_prefix.is_none());
        assert!(!e.learner.windows_preview_active());
    }

    #[test]
    fn only_confirmed_compositions_persist_selection_learning() {
        let dir = std::env::temp_dir().join(format!("shanjie-selection-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut e = engine();
        e.learning_open(&dir).unwrap();
        type_keys(&mut e, "z/ 5 ej3");
        let index = open_maple(&mut e);
        e.pick(index).unwrap();
        let mut other = engine();
        other.learning_open(&dir).unwrap();
        assert_eq!(weight(&other), None);
        assert_eq!(e.reset(ResetMode::Commit).commit, "楓之谷");
        other.learning_open(&dir).unwrap();
        assert_eq!(weight(&other), Some(1.0));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

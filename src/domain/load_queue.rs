/// The initial background load: files handed out to build one at a time,
/// starting from the file the user is on, and which of them have landed.
pub struct LoadQueue<T> {
    slots: Vec<Slot<T>>,
    /// Every file, in review (sidebar) order.
    order: Vec<usize>,
    /// Position in `order` of the file the user is on.
    focus: usize,
}

enum Slot<T> {
    Queued(T),
    Building,
    Done,
}

impl<T> LoadQueue<T> {
    /// Queue the `Some` jobs, to be handed out in `order` starting at
    /// `focus_file`; `None` files are done already. Files missing from `order` go last.
    pub fn new(
        jobs: Vec<Option<T>>,
        order: impl IntoIterator<Item = usize>,
        focus_file: usize,
    ) -> Self {
        let mut listed = vec![false; jobs.len()];
        let mut order: Vec<usize> = order
            .into_iter()
            .filter(|&f| f < jobs.len() && !std::mem::replace(&mut listed[f], true))
            .collect();
        order.extend((0..jobs.len()).filter(|&f| !listed[f]));
        let slots = jobs
            .into_iter()
            .map(|job| job.map_or(Slot::Done, Slot::Queued));
        let mut queue = Self {
            slots: slots.collect(),
            order,
            focus: 0,
        };
        queue.prioritize(focus_file);
        queue
    }

    /// Whether no job is left to hand out (some may still be building).
    pub fn is_empty(&self) -> bool {
        !self
            .slots
            .iter()
            .any(|slot| matches!(slot, Slot::Queued(_)))
    }

    /// Files not done yet: queued or building.
    pub fn outstanding(&self) -> usize {
        let slots = self.slots.iter();
        slots.filter(|slot| !matches!(slot, Slot::Done)).count()
    }

    /// Take the focused file's job, else its next then previous neighbour's,
    /// else the first one onward from it, wrapping around.
    pub fn next(&mut self) -> Option<(usize, T)> {
        let n = self.order.len();
        if n == 0 {
            return None;
        }
        let (order, slots, focus) = (&self.order, &mut self.slots, self.focus);
        let offsets = [0, 1, n - 1].into_iter().chain(2..n);
        offsets
            .map(|offset| order[(focus + offset) % n])
            .find_map(
                |file| match std::mem::replace(&mut slots[file], Slot::Building) {
                    Slot::Queued(job) => Some((file, job)),
                    other => {
                        slots[file] = other;
                        None
                    }
                },
            )
    }

    /// Move the focus to `file`; a file not in the queue's order is ignored.
    pub fn prioritize(&mut self, file: usize) {
        if let Some(place) = self.order.iter().position(|&f| f == file) {
            self.focus = place;
        }
    }

    /// `file`'s build has landed.
    pub fn landed(&mut self, file: usize) {
        if let Some(slot) = self.slots.get_mut(file) {
            *slot = Slot::Done;
        }
    }

    /// Drop the queued jobs among `files`; ones already building still land.
    pub fn skip(&mut self, files: impl IntoIterator<Item = usize>) {
        for file in files {
            if let Some(slot @ Slot::Queued(_)) = self.slots.get_mut(file) {
                *slot = Slot::Done;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A queue over files `0..n` in `order`, minus `absent` (nothing to build).
    fn queue(n: usize, absent: &[usize], order: &[usize], focus: usize) -> LoadQueue<usize> {
        let jobs = (0..n)
            .map(|i| (!absent.contains(&i)).then_some(i))
            .collect();
        LoadQueue::new(jobs, order.iter().copied(), focus)
    }

    fn drain(q: &mut LoadQueue<usize>) -> Vec<usize> {
        std::iter::from_fn(|| q.next())
            .map(|(file, job)| {
                assert_eq!(file, job, "a file's own job comes with it");
                file
            })
            .collect()
    }

    #[test]
    fn drains_focus_then_neighbours_then_onward_wrapping() {
        let mut q = queue(6, &[], &[5, 4, 3, 2, 1, 0], 3);
        // 3 sits third: then 2 below it, 4 above it, then 1, 0 and around to 5.
        assert_eq!(drain(&mut q), [3, 2, 4, 1, 0, 5]);
        assert!(q.is_empty());
        assert!(q.next().is_none());
    }

    #[test]
    fn passes_over_files_with_nothing_to_build() {
        let mut q = queue(6, &[0, 1, 5], &[0, 1, 2, 3, 4, 5], 0);
        assert_eq!(q.outstanding(), 3);
        assert_eq!(drain(&mut q), [2, 3, 4]);
    }

    #[test]
    fn prioritize_moves_the_focus() {
        let mut q = queue(6, &[], &[0, 1, 2, 3, 4, 5], 0);
        assert_eq!(q.next().map(|(f, _)| f), Some(0));
        q.prioritize(4);
        assert_eq!(drain(&mut q), [4, 5, 3, 1, 2]);
    }

    #[test]
    fn prioritize_of_a_taken_file_goes_on_to_its_neighbours() {
        let mut q = queue(5, &[], &[0, 1, 2, 3, 4], 2);
        assert_eq!(q.next().map(|(f, _)| f), Some(2));
        q.prioritize(2);
        assert_eq!(drain(&mut q), [3, 1, 4, 0]);
    }

    #[test]
    fn prioritize_of_a_file_not_in_the_order_is_ignored() {
        let mut q = queue(3, &[], &[0, 1, 2], 1);
        q.prioritize(99);
        assert_eq!(drain(&mut q), [1, 2, 0]);
    }

    #[test]
    fn files_missing_from_the_order_still_drain_last() {
        let mut q = queue(5, &[], &[3, 1, 3, 99], 1);
        assert_eq!(drain(&mut q), [1, 0, 3, 2, 4]);
    }

    #[test]
    fn empty_queue_hands_out_nothing() {
        let mut q = queue(0, &[], &[], 0);
        assert!(q.is_empty());
        assert_eq!(q.outstanding(), 0);
        assert!(q.next().is_none());
    }

    #[test]
    fn outstanding_counts_queued_and_building_until_landed() {
        let mut q = queue(3, &[0], &[0, 1, 2], 0);
        assert_eq!(q.outstanding(), 2);
        assert_eq!(q.next().map(|(f, _)| f), Some(1));
        assert_eq!(q.outstanding(), 2, "building is still outstanding");
        q.landed(1);
        q.landed(1);
        q.landed(99);
        assert_eq!(q.outstanding(), 1, "landing is idempotent and total");
        q.landed(2); // landed without being handed out: done, never handed out
        assert_eq!(q.outstanding(), 0);
        assert!(q.next().is_none());
    }

    #[test]
    fn skip_drops_queued_files_but_building_ones_still_land() {
        let mut q = queue(4, &[3], &[0, 1, 2, 3], 0);
        assert_eq!(q.next().map(|(f, _)| f), Some(0));
        q.skip([0, 1, 1, 3, 99]);
        assert_eq!(q.outstanding(), 2, "0 building, 2 queued");
        assert_eq!(drain(&mut q), [2]);
        q.landed(0);
        q.landed(2);
        assert_eq!(q.outstanding(), 0);
    }

    #[test]
    fn every_file_settles_exactly_once_under_any_interleaving() {
        // Small xorshift so the sequence is fixed without a dependency.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut rand = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..200 {
            let n = 1 + rand(30);
            let order: Vec<usize> = (0..n).map(|_| rand(n + 2)).collect();
            let mut q = queue(n, &[], &order, rand(n));
            let mut built = Vec::new();
            while !q.is_empty() {
                match rand(3) {
                    0 => built.extend(q.next().map(|(f, _)| f)),
                    1 => q.prioritize(rand(n + 2)),
                    _ => q.skip((0..rand(3)).map(|_| rand(n + 2))),
                }
            }
            assert!(q.next().is_none());
            assert_eq!(q.outstanding(), built.len(), "only builds in flight remain");
            for &f in &built {
                q.landed(f);
            }
            assert_eq!(q.outstanding(), 0);
            let total = built.len();
            built.sort_unstable();
            built.dedup();
            assert_eq!(built.len(), total, "no file handed out twice");
        }
    }
}

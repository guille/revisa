/// Which files have been marked as reviewed, by index into the file pairs.
#[derive(Debug)]
pub struct ReviewState {
    reviewed: Vec<bool>,
}

impl ReviewState {
    /// `len` files, none of them reviewed.
    pub fn new(len: usize) -> Self {
        Self {
            reviewed: vec![false; len],
        }
    }

    pub fn is_reviewed(&self, file: usize) -> bool {
        self.reviewed[file]
    }

    pub fn toggle(&mut self, file: usize) {
        self.reviewed[file].toggle();
    }

    pub fn mark_reviewed(&mut self, file: usize) {
        self.reviewed[file] = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_unreviewed_and_toggles() {
        let mut state = ReviewState::new(2);
        assert!(!state.is_reviewed(0));
        state.toggle(1);
        assert!(state.is_reviewed(1));
        assert!(!state.is_reviewed(0));
        state.toggle(1);
        assert!(!state.is_reviewed(1));
    }

    #[test]
    fn mark_reviewed_is_idempotent() {
        let mut state = ReviewState::new(1);
        state.mark_reviewed(0);
        state.mark_reviewed(0);
        assert!(state.is_reviewed(0));
    }
}

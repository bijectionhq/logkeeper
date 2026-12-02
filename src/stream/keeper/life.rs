//! The durable lifecycle of a stream copy.

#[derive(Clone, Debug, Default)]
#[cfg(test)]
pub(super) enum FixtureLife<S> {
    #[default]
    Absent,
    Live(S),
    Gone,
}

#[cfg(test)]
impl<S> FixtureLife<S> {
    pub fn is_gone(&self) -> bool {
        matches!(self, Self::Gone)
    }

    pub fn lose(&mut self) {
        *self = Self::Gone;
    }

    pub fn apply(&mut self, next: Self) {
        if !self.is_gone() {
            *self = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gone_absorbs_an_old_join_or_synchronization() {
        let mut life = FixtureLife::<_>::Live(1);
        life.lose();
        life.apply(FixtureLife::Live(0));
        assert!(life.is_gone());
    }
}

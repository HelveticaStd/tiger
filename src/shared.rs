//! Data that can be used by more than one [`Everything`](crate::Everything).

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// Like [`Arc`], but it can be changed as long as it has not been cloned.
#[derive(Debug, Default)]
pub struct Shared<T>(Arc<T>);

impl<T> Shared<T> {
    pub fn new(data: T) -> Self {
        Self(Arc::new(data))
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Shared<T> {
    /// # Panics
    /// Panics if there are clones.
    fn deref_mut(&mut self) -> &mut T {
        Arc::get_mut(&mut self.0).expect("internal error: changing shared data")
    }
}

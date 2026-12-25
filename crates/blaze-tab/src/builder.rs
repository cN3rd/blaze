//! Container assembly for the TAB parser, isolated from its syntax state.

use core::alloc::Allocator;

use blaze_own::{String, Vec};

use crate::value::{Map, Value};

enum Container<A: Allocator + Clone> {
    List(Vec<Value<A>, A>),
    Map { entries: Map<A>, key: Option<String<A>> },
}

pub(super) struct Builder<A: Allocator + Clone> {
    alloc: A,
    root: Option<Value<A>>,
    stack: Vec<Container<A>, A>,
    error: Option<&'static str>,
}

impl<A: Allocator + Clone> Builder<A> {
    pub(super) fn new_in(alloc: A) -> Self {
        Self { alloc: alloc.clone(), root: None, stack: Vec::new_in(alloc), error: None }
    }

    pub(super) fn alloc(&self) -> &A { &self.alloc }

    pub(super) fn start_list(&mut self, _: usize) {
        self.stack.push(Container::List(Vec::new_in(self.alloc.clone())));
    }

    pub(super) fn start_map(&mut self, _: usize) {
        self.stack.push(Container::Map { entries: Map::new_in(self.alloc.clone()), key: None });
    }

    pub(super) fn key(&mut self, key: String<A>) -> Result<(), ()> {
        match self.stack.last_mut() {
            Some(Container::Map { entries, key: pending }) if pending.is_none() => {
                if entries.contains_key(key.as_str()) { return Err(()); }
                *pending = Some(key);
                Ok(())
            }
            _ => {
                self.error = Some("map key outside a map or before its previous value");
                Err(())
            }
        }
    }

    pub(super) fn key_last_wins(&mut self, key: String<A>) {
        match self.stack.last_mut() {
            Some(Container::Map { key: pending, .. }) if pending.is_none() => *pending = Some(key),
            _ => self.error = Some("map key outside a map or before its previous value"),
        }
    }

    pub(super) fn value(&mut self, value: Value<A>) {
        match self.stack.last_mut() {
            Some(Container::List(list)) => list.push(value),
            Some(Container::Map { entries, key }) => match key.take() {
                Some(key) => { drop(entries.insert(key, value)); }
                None => self.error = Some("map value without a key"),
            },
            None if self.root.is_none() => self.root = Some(value),
            None => self.error = Some("multiple root values"),
        }
    }

    pub(super) fn end(&mut self) {
        match self.stack.pop() {
            Some(Container::List(items)) => self.value(Value::List(items)),
            Some(Container::Map { entries, key: None }) => self.value(Value::Map(entries)),
            Some(Container::Map { key: Some(_), .. }) => self.error = Some("map key without a value"),
            None => self.error = Some("closing an unopened container"),
        }
    }

    pub(super) fn finish(self) -> Result<Option<Value<A>>, &'static str> {
        if let Some(error) = self.error { return Err(error); }
        if !self.stack.is_empty() { return Err("unfinished container"); }
        Ok(self.root)
    }
}

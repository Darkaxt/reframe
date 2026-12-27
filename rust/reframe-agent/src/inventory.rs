//! Install deferred tools and apply current visibility together at each model boundary.
use super::*;

impl Session {
    pub(super) fn inventory(&mut self, tools: &[Value], interactive: bool) -> Result<Vec<Value>, String> {
        let web_search = interactive
            .then(|| search::schema(self))
            .flatten()
            .filter(|s| self.visible(s));
        self.extensions.set_web_search(web_search);
        let available: Vec<_> = tools
            .iter()
            .cloned()
            .chain(self.extensions.available(&self.policy))
            .filter(|t| self.visible(t))
            .collect();
        let mut names = HashSet::new();
        if !available.iter().all(|t| names.insert(&t["name"])) {
            return Err("Conflicting tool names".into());
        }
        Ok(available)
    }
}

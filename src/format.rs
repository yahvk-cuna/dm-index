pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    // Conservative estimate (~3.5 bytes/token so mixed code + CJK never under-estimates).
    (text.len() * 10).div_ceil(35)
}

pub struct TokenBudget {
    pub max_tokens: usize,
    pub used_tokens: usize,
    buf: String,
    pub shown: usize,
    pub total: usize,
    explicit_total: Option<usize>,
    pub truncated: bool,
}

impl TokenBudget {
    pub fn new(max_tokens: usize) -> Self {
        Self {
            max_tokens,
            used_tokens: 0,
            buf: String::new(),
            shown: 0,
            total: 0,
            explicit_total: None,
            truncated: false,
        }
    }

    /// Push a header or mandatory line without counting toward truncation gating,
    /// though still accounting for its token cost.
    pub fn push_header(&mut self, text: &str) {
        self.used_tokens += estimate_tokens(text);
        self.buf.push_str(text);
    }

    /// Try to append a logical item block; returns `false` if budget would be exceeded
    /// (always allows at least 1 item so output is never empty when matches exist).
    pub fn try_push_item(&mut self, block: &str) -> bool {
        self.total += 1;
        let cost = estimate_tokens(block);
        if self.max_tokens > 0
            && self.shown > 0
            && self.used_tokens + cost > self.max_tokens
        {
            self.truncated = true;
            return false;
        }
        self.used_tokens += cost;
        self.buf.push_str(block);
        self.shown += 1;
        true
    }

    pub fn push_raw(&mut self, text: &str) {
        self.used_tokens += estimate_tokens(text);
        self.buf.push_str(text);
    }

    pub fn set_total(&mut self, total: usize) {
        self.explicit_total = Some(total);
    }

    pub fn finish(mut self, hint: &str) -> String {
        if self.truncated {
            if !self.buf.ends_with('\n') {
                self.buf.push('\n');
            }
            let total = self.explicit_total.unwrap_or(self.total);
            self.buf.push_str(&format!(
                "[truncated: {}/{} shown (~{} tok / limit {}); {}]\n",
                self.shown, total, self.used_tokens, self.max_tokens, hint
            ));
        }
        self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_budget_keeps_first_item_and_truncates_overflow() {
        let mut budget = TokenBudget::new(10);
        let first = "first_entry_longer_than_budget\n";
        let second = "second_entry\n";
        assert!(budget.try_push_item(first), "first item must always fit");
        assert!(!budget.try_push_item(second), "overflow item must truncate");
        assert!(budget.truncated);
        budget.set_total(5);
        let out = budget.finish("pass --max-tokens 0");
        assert!(out.contains(first));
        assert!(!out.contains(second));
        assert!(out.contains("[truncated: 1/5 shown"));
        assert!(out.contains("pass --max-tokens 0"));
    }

    #[test]
    fn token_budget_zero_means_unlimited() {
        let mut budget = TokenBudget::new(0);
        for i in 0..50 {
            assert!(budget.try_push_item(&format!("item_{i:02}_payload\n")));
        }
        assert!(!budget.truncated);
        assert_eq!(budget.shown, 50);
        let out = budget.finish("unused");
        assert!(!out.contains("[truncated:"));
    }
}

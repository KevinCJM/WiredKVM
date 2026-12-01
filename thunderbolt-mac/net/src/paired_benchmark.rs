//! Read-only identity access for the optional Cargo example. Excluded from the application.
use super::*;

impl Trust {
    pub fn paired_keychain(role: &str) -> io::Result<Self> {
        Self::load_paired(role, Arc::new(Keychain))
    }

    fn load_paired(role: &str, items: Arc<dyn Items>) -> io::Result<Self> {
        if !matches!(role, "book" | "mini") {
            return Err(invalid("unknown benchmark role"));
        }
        let peer_account = format!("{role}.peer");
        if items.get(&peer_account)?.is_none() {
            return Err(denied("pair the two apps before benchmarking"));
        }
        let key = items
            .get(&format!("{role}.identity"))?
            .ok_or_else(|| denied("paired identity is missing"))?;
        Ok(Self {
            secret: Arc::new(Zeroizing::new(key)),
            peer_account,
            items,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_a_paired_identity_never_provisions_a_missing_key() {
        // A separate fixture identity ensures the Book namespace is empty.
        let items = Trust::ephemeral("fixture").unwrap().items;
        assert!(Trust::load_paired("book", items.clone()).is_err());
        assert!(items.get("book.identity").unwrap().is_none());
        items.add("book.peer", &[2; 32]).unwrap();
        assert!(Trust::load_paired("book", items.clone()).is_err());
        assert!(items.get("book.identity").unwrap().is_none());
        items.add("book.identity", &[1; 32]).unwrap();
        assert!(Trust::load_paired("book", items)
            .unwrap()
            .is_paired()
            .unwrap());
    }
}

pub fn entry() {}

#[tokio::test]
async fn probe() {
    crate::test_support::read();
}

#[cfg(test)]
impl crate::test_support::Fixture {
    fn probe() {
        super::test_support::read();
    }
}

mod inline {
    #[path = "attached.rs"]
    mod child;
}

#[path = "relocated"]
mod redirected {
    #[path = "attached.rs"]
    mod child;
}

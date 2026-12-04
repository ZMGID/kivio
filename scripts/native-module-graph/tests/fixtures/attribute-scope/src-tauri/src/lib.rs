mod owner;

mod test_support {
    pub struct Fixture;

    pub fn read() {
        crate::owner::entry();
    }
}

pub mod production {}

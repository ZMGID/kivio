mod historical_left {
    use crate::historical_right as right;
}

mod historical_right {
    use crate::historical_left as left;
    use crate::rejoined as returning;
}

mod rejoined {
    use crate::historical_right as right;
}

mod independent_left {
    use crate::independent_right as right;
}

mod independent_right {
    use crate::independent_left as left;
}

mod retired {}

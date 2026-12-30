use crate::single::{Answer, Claim, settle};

/// Runs the claim over made-up answers: what each look finds, in turn.
/// Gives what was decided and how many times it waited.
fn settled(looks: &[(bool, Answer)]) -> (&'static str, usize) {
    let (mut taken, mut asked, mut waited) = (0, 0, 0);
    let decided = settle(
        || {
            taken += 1;
            looks[taken - 1].0.then_some(())
        },
        || {
            asked += 1;
            looks[asked - 1].1
        },
        || {
            waited += 1;
            waited < looks.len()
        },
    );
    let word = match decided {
        Claim::First(()) => "first",
        Claim::Shown => "shown",
        Claim::Stuck => "stuck",
    };
    (word, waited)
}

#[test]
fn one_start_opens_the_window_and_the_next_ones_bring_it_forward() {
    use Answer::*;
    // Nobody else.
    assert_eq!(settled(&[(true, NotThere)]), ("first", 0));
    // It runs: hidden, minimised or in sight, it answers the same.
    assert_eq!(settled(&[(false, Came)]), ("shown", 0));
    // Both started at once: the other one has the claim and no window yet.
    assert_eq!(
        settled(&[(false, NotThere), (false, NotThere), (false, Came)]),
        ("shown", 2)
    );
    // Busy for a moment.
    assert_eq!(settled(&[(false, Silent), (false, Came)]), ("shown", 1));
    // It left meanwhile: this start takes its place.
    assert_eq!(
        settled(&[(false, NotThere), (true, NotThere)]),
        ("first", 1)
    );
    // Hung, or without a window at all: never a second one.
    assert_eq!(settled(&[(false, Silent); 3]), ("stuck", 3));
    assert_eq!(settled(&[(false, NotThere); 3]), ("stuck", 3));
    // One from before the claim existed.
    assert_eq!(settled(&[(true, Came)]), ("shown", 0));
}

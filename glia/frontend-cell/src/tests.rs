use super::{compile, faults, profile::*};

const SOURCE: &[u8] = include_bytes!("../../frontend/tests/fixtures/specialize/initialize.glia");

#[test]
fn shared_work_exhausts_each_phase_and_retries_exactly() {
    let mut work = WORK;
    let expected = compile(SOURCE, &mut work, PLAN, EMIT).unwrap();
    let cost = WORK - work;
    let mut phases = Vec::new();
    for mut allowance in 0..cost {
        let diagnostic = compile(SOURCE, &mut allowance, PLAN, EMIT).unwrap_err();
        let message = std::str::from_utf8(&diagnostic).unwrap();
        assert_eq!(allowance, 0);
        let phase = ["check resource", "IR", "specialization", "emission"]
            .into_iter()
            .find(|p| message.contains(&format!("{p} WorkLimit")))
            .unwrap_or_else(|| panic!("{message}"));
        if phases.last() != Some(&phase) {
            phases.push(phase);
        }
    }
    assert_eq!(
        phases,
        ["check resource", "IR", "specialization", "emission"]
    );
    let mut exact = cost;
    assert_eq!(compile(SOURCE, &mut exact, PLAN, EMIT).unwrap(), expected);
    assert_eq!(exact, 0);
}

#[test]
fn late_output_failure_never_returns_a_prefix() {
    let mut work = WORK;
    faults::TRIAL.set(Some((0, 0)));
    let expected = compile(SOURCE, &mut work, PLAN, EMIT).unwrap();
    let last = faults::TRIAL.take().unwrap().0;
    faults::TRIAL.set(Some((0, last)));
    let rejected = compile(SOURCE, &mut work, PLAN, EMIT);
    faults::TRIAL.set(None);
    let diagnostic = String::from_utf8(rejected.unwrap_err()).unwrap();
    assert!(diagnostic.contains("emission Allocation"), "{diagnostic}");

    let mut emit = EMIT;
    emit.output_bytes = expected.len() - 1;
    let limit = compile(SOURCE, &mut work, PLAN, emit).unwrap_err();
    assert!(std::str::from_utf8(&limit)
        .unwrap()
        .contains("emission OutputLimit"));
    emit.output_bytes += 1;
    assert_eq!(compile(SOURCE, &mut work, PLAN, emit).unwrap(), expected);
}

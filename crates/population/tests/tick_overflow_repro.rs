use population::{Activity, AmbientBehaviour, Npc, Population, Schedule, ScheduleRow, Vec3};

#[test]
fn stepping_a_npc_at_max_tick_count_does_not_panic() {
    let schedule = Schedule::new(vec![ScheduleRow::new(0, Activity::Idle, "home")]).unwrap();
    let mut npc = Npc::new(
        "n",
        "N",
        "r",
        Vec3::new(0.0, 0.0, 0.0),
        schedule,
        AmbientBehaviour::Idle,
    );
    npc.ticks_run = u64::MAX;
    let mut population = Population::new(vec![npc]);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        population.step(0, &Vec3::new(0.0, 0.0, 0.0), 0)
    }));
    assert!(result.is_ok(), "stepping at counter boundary panicked");
}

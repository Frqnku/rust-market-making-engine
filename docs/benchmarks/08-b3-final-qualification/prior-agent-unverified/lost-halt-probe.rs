#[test]
fn b3_lost_halt_suffix_requires_fresh_evidence_but_loses_manual_latch() {
    use mm_engine::risk::RiskReason;

    let original = Scratch::new();
    let crash_image = Scratch::new();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create(&original, false);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);

    let prefix = fs::read(original.wal()).unwrap();
    let (entered, release) = runtime.core.journal.pause_next(Kind::Halt);
    assert_eq!(runtime.try_observe(RiskEvent::Halt, at(2 * STEP)).unwrap(),
               Some(EventOutcome::Observed));
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!runtime.is_durable().unwrap());
    assert!(runtime.writer().snapshot(at(2 * STEP)).reasons.contains(RiskReason::ManualHalt));
    assert_eq!(fs::read(original.wal()).unwrap(), prefix);
    fs::write(crash_image.wal(), prefix).unwrap();
    release.send(()).unwrap();
    h.drain(&mut runtime);
    drop(runtime);

    let durable_halt = reopen(&original, false);
    assert!(durable_halt.writer().snapshot(at(2 * STEP)).reasons.contains(RiskReason::ManualHalt));

    let mut lost_halt = reopen(&crash_image, false);
    assert!(!lost_halt.core.runtime.activation);
    assert!(!lost_halt.writer().snapshot(at(STEP)).reasons.contains(RiskReason::ManualHalt));
    assert_eq!(h.observe(&mut lost_halt, RiskEvent::Activate, STEP),
               Some(EventOutcome::RecoveryRefused));
    h.qualify(&mut lost_halt, configuration, 2 * STEP, 2, MID);
    h.start(&mut lost_halt, place(configuration, 2, MID, Side::Buy), 2 * STEP);
    let mut transport = Transport { ready: [true; 2], auto_answer: true, ..Transport::default() };
    h.stage(&mut lost_halt, &mut transport, 2 * STEP, ExecutionStage::Idle);
    h.drain(&mut lost_halt);
    assert_eq!(transport.sent.len(), 1);
    println!("durable_halt_latch=present missing_halt_latch=absent early_activate=refused qualified_simulation_handoffs=1");
}

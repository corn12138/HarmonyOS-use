use super::*;
use image::Rgb;
const GUARD: Rect = [2, 2, 22, 22];
const A: Rect = [30, 2, 50, 22];
const B: Rect = [60, 2, 80, 22];

fn frame(erased: &[Rect]) -> Frame {
    let mut image = RgbImage::from_fn(84, 30, |x, y| {
        Rgb([if (x / 4 + y / 4) % 2 == 0 { 20 } else { 230 }; 3])
    });
    for &[l, t, r, b] in erased {
        for y in t..b {
            for x in l..r {
                image.put_pixel(x, y, Rgb([130; 3]));
            }
        }
    }
    Frame {
        screen: (168, 60),
        image,
        device_bytes: 100,
    }
}

fn prepared() -> (VisualSession, Request) {
    let mut session = VisualSession::default();
    let report = session
        .run(
            "phone",
            &Request::default(),
            || Ok(frame(&[])),
            || unreachable!(),
            |_, _| unreachable!(),
        )
        .unwrap();
    (
        session,
        Request {
            frame: report.frame,
            guard: Some(GUARD),
            targets: vec![A, B],
        },
    )
}

#[test]
fn two_inputs_use_three_fresh_frames_and_original_screen_coordinates() {
    let (mut session, request) = prepared();
    let mut frames = [frame(&[]), frame(&[A]), frame(&[A, B])].into_iter();
    let mut clicks = vec![];
    let report = session
        .run(
            "phone",
            &request,
            || Ok(frames.next().unwrap()),
            || Ok(()),
            |x, y| {
                clicks.push((x, y));
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(clicks, [(80, 24), (140, 24)]);
    assert_eq!(
        (
            report.acknowledged,
            report.changed,
            report.device_image_bytes
        ),
        (2, 2, 300)
    );
    assert_eq!(report.stop, None);
    assert!(session
        .run(
            "phone",
            &request,
            || unreachable!(),
            || unreachable!(),
            |_, _| unreachable!()
        )
        .is_err());
}

#[test]
fn frame_target_geometry_and_every_box_are_checked_before_injection() {
    let (mut session, mut request) = prepared();
    assert!(session
        .run(
            "another",
            &request,
            || unreachable!(),
            || unreachable!(),
            |_, _| unreachable!()
        )
        .is_err());
    request.targets[1] = [110, 2, 130, 5];
    assert!(session
        .run(
            "phone",
            &request,
            || unreachable!(),
            || unreachable!(),
            |_, _| unreachable!()
        )
        .is_err());
    request.targets[1] = B;
    let mut rotated = frame(&[]);
    rotated.screen = (60, 168);
    let r = session
        .run(
            "phone",
            &request,
            || Ok(std::mem::replace(&mut rotated, frame(&[]))),
            || unreachable!(),
            |_, _| unreachable!(),
        )
        .unwrap();
    assert_eq!(r.stop.as_deref(), Some("scene_changed"));
    assert!(frame(&[A]).check_box(A).is_err());
}

#[test]
fn later_target_drift_and_scene_replacement_stop_at_the_first_unverified_step() {
    for (changed, expected, verified) in [
        (&[A, B][..], "target_changed", 1),
        (&[A, GUARD][..], "scene_changed", 0),
    ] {
        let (mut session, request) = prepared();
        let mut frames = [frame(&[]), frame(changed)].into_iter();
        let r = session
            .run(
                "phone",
                &request,
                || Ok(frames.next().unwrap()),
                || Ok(()),
                |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(
            (r.acknowledged, r.changed, r.stop.as_deref()),
            (1, verified, Some(expected))
        );
    }
}

#[test]
fn an_unchanged_frame_retries_only_observation_and_partial_errors_cannot_replay() {
    let (mut session, request) = prepared();
    let unchanged = session
        .run(
            "phone",
            &request,
            || Ok(frame(&[])),
            || Ok(()),
            |_, _| Ok(()),
        )
        .unwrap();
    assert_eq!(
        (
            unchanged.acknowledged,
            unchanged.changed,
            unchanged.capture_ms.len()
        ),
        (1, 0, 4)
    );
    assert_eq!(unchanged.stop.as_deref(), Some("no_visible_change"));
    for send_ok in [true, false] {
        let (mut session, request) = prepared();
        let mut rows = [Ok(frame(&[])), Err(HmError::no_device())].into_iter();
        let r = session
            .run(
                "phone",
                &request,
                || rows.next().unwrap(),
                || Ok(()),
                |_, _| {
                    if send_ok {
                        Ok(())
                    } else {
                        Err(HmError::outcome_unknown("disconnect"))
                    }
                },
            )
            .unwrap();
        assert_eq!(r.acknowledged, usize::from(send_ok));
        assert_eq!(
            r.stop.as_deref(),
            Some(if send_ok {
                "observation_failed"
            } else {
                "input_unknown"
            })
        );
        assert!(session.image().is_none());
        assert!(session
            .run(
                "phone",
                &request,
                || unreachable!(),
                || unreachable!(),
                |_, _| unreachable!()
            )
            .is_err());
    }
}

#[test]
fn only_changes_since_the_immediate_pre_click_frame_count_as_feedback() {
    let (mut session, mut request) = prepared();
    request.targets.truncate(1);
    let mut first = true;
    let report = session
        .run(
            "phone",
            &request,
            || {
                let right = if std::mem::take(&mut first) { 31 } else { 32 };
                Ok(frame(&[[30, 2, right, 22]]))
            },
            || Ok(()),
            |_, _| Ok(()),
        )
        .unwrap();
    assert_eq!(
        (report.acknowledged, report.changed, report.stop.as_deref()),
        (1, 0, Some("no_visible_change"))
    );
}

use blaze_drive::{Kind, Locate, Name, Part};
use blaze_engine::SVec;
use blaze_ids::ContentId;

#[test]
fn skipped_target_has_no_body_task() {
    let file = Name::file(b"src/bin/x.rs");
    let body = Name::new(Kind::BodyCheck, ContentId::of("skipped target body", b"x"));
    let mut record = crate::work::Record::new(file);
    record.parts.push(Part {
        name: body,
        locate: Locate::Source(ContentId::of("skipped target source", b"x")),
        place: 0,
    });
    let mut path = SVec::new();
    path.extend_from_slice(b"src/bin/x.rs");
    let outlined = [crate::engine_tasks::Outlined {
        name: file,
        path,
        source: ContentId::of("skipped target file", b"x"),
        outline_source: ContentId::of("skipped target outline", b"x"),
        edition: 3,
        made: Ok(record),
    }];
    assert!(
        crate::engine_bodies::plan_views::<blaze_drive::view::Production>(
            &outlined,
            &[file],
            &[],
            None
        )
        .expect("plan body views")
        .is_empty()
    );
    assert_eq!(
        crate::engine_bodies::plan_views::<blaze_drive::view::Production>(
            &outlined,
            &[],
            &[],
            None
        )
        .expect("plan body views")
        .len(),
        1
    );
}

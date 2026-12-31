//! Writing a document of a provider that fails, and in a process that dies,
//! half way (L3-F37). The provider is the suite's own (`RnTestProvider`),
//! which production code refuses to open (L6-F58): the two methods that copy
//! are the same, past that check.

use std::path::PathBuf;

use super::harness::{Instrumentation, java};
use super::services::package;
use crate::jni_host::{Arg, Class};
use crate::services::{Documents, JavaDocuments, UnsettledDocument, cache_dir, files_dir};

/// More than a pipe holds, so that the writer is still at it when the
/// provider stops.
const LENGTH: usize = 400_000;
/// How much of it the provider takes.
const TAKEN: i32 = 100_000;

fn text(of: u8) -> Vec<u8> {
    (0..LENGTH).map(|at| if at % 64 == 63 { b'\n' } else { of }).collect()
}

fn uri() -> String {
    format!("content://{}.rn.test/document", package())
}

fn kept_in() -> PathBuf {
    files_dir().expect("a files directory").join("suite-documents")
}

fn documents() -> Documents<JavaDocuments> {
    Documents::new(kept_in(), JavaDocuments(Class::Probe))
}

fn fault(how: &str, times: i32) {
    let args = [Arg::Str(how), Arg::Int(times), Arg::Int(TAKEN)];
    java(Class::Probe, "documentFault", "(Ljava/lang/String;II)V", &args);
}

/// What the document's provider hands out.
fn held() -> Vec<u8> {
    let copy = cache_dir().expect("a cache directory").join("suite-document-read");
    let path = copy.to_string_lossy().into_owned();
    let error = java(
        Class::Probe,
        "documentOut",
        "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
        &[Arg::Str(&uri()), Arg::Str(&path)],
    )
    .string();
    assert_eq!(error, None, "the document is read");
    std::fs::read(copy).expect("the copy")
}

/// A document that holds `text(b'o')`, with nothing kept of it.
fn begin() -> Documents<JavaDocuments> {
    fault("", 0);
    match std::fs::remove_dir_all(kept_in()) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => panic!("{error}"),
        _ => {}
    }
    somebody_writes(&text(b'o'));
    documents()
}

/// Another application writes the document: past this one, which keeps
/// nothing of it.
fn somebody_writes(bytes: &[u8]) {
    let document = cache_dir().expect("a cache directory").join("suite-document");
    std::fs::write(document, bytes).expect("the document");
}

fn kept() -> usize {
    std::fs::read_dir(kept_in()).map_or(0, Iterator::count)
}

/// What the writer's process does (`RnTestWriter`).
pub(crate) fn write_document_in_this_process() {
    if let Err(error) = documents().write(&uri(), &text(b'n')) {
        rustnative_core::log::error(&format!("the suite's writer: {error}"));
    }
}

fn writer_dies() {
    fault("die", 1);
    assert!(java(Class::Probe, "writerDies", "()Z", &[]).bool(), "the writer's process ends");
    let left = held();
    assert_eq!(left.len(), usize::try_from(TAKEN).expect("a length"), "the document is cut off");
    assert!(text(b'n').starts_with(&left), "in the middle of the new text");
}

pub(super) fn a_write_that_fails_half_way_leaves_the_old_document(_: &Instrumentation) {
    let documents = begin();
    fault("cut", 1);
    let error = documents.write(&uri(), &text(b'n')).expect_err("the provider failed");
    assert!(error.to_string().contains("has its old contents"), "{error}");
    assert!(held() == text(b'o'), "the old text is there, all of it");
    assert_eq!(kept(), 0, "and nothing is kept");
    documents.write(&uri(), &text(b'n')).expect("written");
    assert!(held() == text(b'n'), "the new text is there");
    assert_eq!(kept(), 0, "and nothing is kept");
}

pub(super) fn a_write_cut_off_with_its_process_is_finished_at_the_next_start(_: &Instrumentation) {
    let documents = begin();
    writer_dies();
    documents.settle_all();
    assert!(held() == text(b'n'), "the new text is there, all of it");
    assert_eq!(kept(), 0, "and nothing is kept");
}

pub(super) fn a_write_cut_off_without_a_grant_is_kept_until_there_is_one(_: &Instrumentation) {
    let documents = begin();
    writer_dies();
    fault("refuse", 99);
    documents.settle_all();
    let unsettled = documents.unsettled();
    fault("", 0);
    let [left] = unsettled.as_slice() else { panic!("one is kept: {}", unsettled.len()) };
    assert_eq!(left.uri, uri());
    assert!(std::fs::read(&left.new).expect("the new text") == text(b'n'), "the new text is kept");
    let old = left.old.as_ref().expect("the old text");
    assert!(std::fs::read(old).expect("the old text") == text(b'o'), "and the old one");
    documents.before_reading(&uri()).expect("there is a grant again");
    assert!(held() == text(b'n'), "and the new text, all of it");
    assert_eq!(kept(), 0, "and nothing is kept");
}

/// The one write that is set aside, with both of its versions.
fn one_is_kept(documents: &Documents<JavaDocuments>) -> UnsettledDocument {
    let mut unsettled = documents.unsettled();
    assert_eq!(unsettled.len(), 1, "one is kept");
    let left = unsettled.remove(0);
    assert_eq!(left.uri, uri());
    assert!(std::fs::read(&left.new).expect("the new text") == text(b'n'), "the new text is kept");
    let old = left.old.as_ref().expect("the old text");
    assert!(std::fs::read(old).expect("the old text") == text(b'o'), "and the old one");
    left
}

/// Android lets no application make a hard link, which a host's folder
/// allows: what is kept has to get out of the way without one.
pub(super) fn a_document_somebody_changed_after_a_cut_off_write_is_read_and_written(
    _: &Instrumentation,
) {
    let documents = begin();
    writer_dies();
    somebody_writes(&text(b's'));
    documents.before_reading(&uri()).expect("it is theirs, and can be read");
    assert!(held() == text(b's'), "as they wrote it");
    one_is_kept(&documents);
    documents.write(&uri(), &text(b'x')).expect("and it can be written");
    assert!(held() == text(b'x'), "the next text is there, all of it");
    one_is_kept(&documents).discard().expect("discarded");
    assert_eq!(kept(), 0, "and nothing is kept");
}

pub(super) fn a_cut_off_write_nobody_may_read_does_not_stop_the_next(_: &Instrumentation) {
    let documents = begin();
    writer_dies();
    fault("unreadable", 99);
    let written = documents.write(&uri(), &text(b'x'));
    fault("", 0);
    written.expect("a grant to write alone is enough");
    assert!(held() == text(b'x'), "the next text is there, all of it");
    one_is_kept(&documents).discard().expect("discarded");
    assert_eq!(kept(), 0, "and nothing is kept");
}

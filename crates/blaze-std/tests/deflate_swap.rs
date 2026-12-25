#![cfg(feature = "image")]

use blaze_own::{Alloc, Vec};
use bstd::{image, zip};

#[test]
fn png_and_zip_round_trip_through_flate2() {
    let alloc = Alloc::global();
    let mut pixels = Vec::new_in(alloc);
    pixels.extend_from_slice(&[255, 0, 32, 255, 0, 192, 5, 255]);
    let image = image::Image::new(2, 1, image::Color::Rgba, image::Depth::Eight, pixels)
        .expect("valid pixels");
    let png = image::encode(&image, alloc).expect("PNG encode");
    let decoded = image::decode(png.as_slice(), alloc, image::Limits::DEFAULT).expect("PNG decode");
    assert_eq!(decoded.pixels(), image.pixels());

    let mut archive = zip::ZipWriter::new_in(alloc);
    archive.add_file("image.png", png.as_slice(), zip::Compression::Deflate).expect("ZIP encode");
    let bytes = archive.finish().expect("ZIP finish");
    let reader = zip::ZipReader::open_in(bytes.as_slice(), zip::ZipLimits::USUAL, alloc).expect("ZIP open");
    let index = reader.find("image.png").expect("entry");
    let extracted = reader.read_entry_in(index, alloc).expect("ZIP decode");
    assert_eq!(extracted.as_slice(), png.as_slice());
}

#[test]
fn deflated_zip_obeys_decoded_size_limit() {
    let alloc = Alloc::global();
    let mut archive = zip::ZipWriter::new_in(alloc);
    archive.add_file("bomb.bin", &[0; 8192], zip::Compression::Deflate).expect("ZIP encode");
    let bytes = archive.finish().expect("ZIP finish");
    let limits = zip::ZipLimits { most_entry_bytes: 1024, ..zip::ZipLimits::USUAL };
    assert!(matches!(zip::ZipReader::open_in(bytes.as_slice(), limits, alloc), Err(zip::ZipError::EntryTooLarge { .. })));
}

#[test]
fn png_rejects_an_idat_larger_than_its_declared_rows() {
    let alloc = Alloc::global();
    let mut pixels = Vec::new_in(alloc);
    pixels.extend_from_slice(&[255, 0, 32, 255, 0, 192, 5, 255]);
    let image = image::Image::new(2, 1, image::Color::Rgba, image::Depth::Eight, pixels)
        .expect("valid pixels");
    let mut png = image::encode(&image, alloc).expect("PNG encode");
    let bytes = png.as_mut_slice();
    bytes[16..20].copy_from_slice(&1u32.to_be_bytes());
    let crc = crc32fast::hash(&bytes[12..29]);
    bytes[29..33].copy_from_slice(&crc.to_be_bytes());

    assert!(matches!(
        image::decode(bytes, alloc, image::Limits::DEFAULT),
        Err(image::ImageError::Inflate(_) | image::ImageError::DataSize { .. }),
    ));
}

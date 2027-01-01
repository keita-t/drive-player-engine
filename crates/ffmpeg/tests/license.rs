//! The engine is to be distributed with FFmpeg under the LGPL 2.1, so nothing else may be linked.

use std::ffi::CStr;

#[test]
fn the_linked_ffmpeg_is_under_the_lgpl() {
    // SAFETY: both give static strings.
    let (license, configuration) =
        unsafe { (CStr::from_ptr(ffmpeg_sys::avcodec_license()), CStr::from_ptr(ffmpeg_sys::avcodec_configuration())) };
    assert_eq!(license.to_str(), Ok("LGPL version 2.1 or later"));
    for switch in ["--enable-gpl", "--enable-version3", "--enable-nonfree"] {
        assert!(!configuration.to_str().unwrap().contains(switch), "FFmpeg was configured with {switch}");
    }
}

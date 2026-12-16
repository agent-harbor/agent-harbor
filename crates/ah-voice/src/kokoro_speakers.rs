// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Speaker tables of the Kokoro TTS releases that sherpa-onnx packages.
//!
//! A Kokoro model picks its voice by speaker ID (`sid`): an index into the
//! style embeddings of the release's `voices.bin`. `voices.bin` carries no
//! names; each sherpa-onnx export records them in the model's own ONNX
//! metadata as `speaker_names` (next to `n_speakers`, `id2speaker` and
//! `speaker2id`). The releases do not share an ID space: speaker 3 is
//! `af_heart` in v1.0 and `zf_001` in v1.1, which has no `af_heart` at all.
//! A voice name therefore means something only together with the release of
//! the configured model, which [`KokoroRelease::for_model_path`] tells from
//! the sherpa-onnx archive directory name.
//!
//! Upstream sources:
//! - archives: <https://github.com/k2-fsa/sherpa-onnx/releases/tag/tts-models>
//! - v1.0 map: <https://k2-fsa.github.io/sherpa/onnx/tts/pretrained_models/kokoro.html#map-between-speaker-id-and-speaker-name>
//! - v1.1 map: <https://k2-fsa.github.io/sherpa/onnx/tts/all/Chinese-English/kokoro-multi-lang-v1_1.html#speaker-id-to-speaker-name-sid-name>
//! - v1.1 voices: <https://huggingface.co/hexgrad/Kokoro-82M-v1.1-zh>
//!
//! To support another release, copy the `speaker_names` value out of its
//! `model*.onnx` metadata into a new [`KokoroRelease`] and list it in
//! [`KOKORO_RELEASES`]. `tests/kokoro_speaker_map.rs` fails while the shipped
//! `configs/voice/local-models.toml` names a Kokoro model directory that no
//! release here claims, so a model bump cannot ship without its table.

use std::path::Path;

/// `speaker_names` from the ONNX metadata of `model.int8.onnx` in
/// `kokoro-int8-multi-lang-v1_0.tar.bz2` (`n_speakers=54`), verbatim. The
/// archive rebuilt upstream on 2026-10-26 appended the Spanish `em_santa` as
/// speaker 53; IDs 0-52 are those of the earlier 53-speaker archive.
const KOKORO_V1_0_SPEAKER_NAMES: &str = "\
    af_alloy,af_aoede,af_bella,af_heart,af_jessica,af_kore,af_nicole,af_nova,af_river,\
    af_sarah,af_sky,am_adam,am_echo,am_eric,am_fenrir,am_liam,am_michael,am_onyx,\
    am_puck,am_santa,bf_alice,bf_emma,bf_isabella,bf_lily,bm_daniel,bm_fable,bm_george,\
    bm_lewis,ef_dora,em_alex,ff_siwis,hf_alpha,hf_beta,hm_omega,hm_psi,if_sara,\
    im_nicola,jf_alpha,jf_gongitsune,jf_nezumi,jf_tebukuro,jm_kumo,pf_dora,pm_alex,\
    pm_santa,zf_xiaobei,zf_xiaoni,zf_xiaoxiao,zf_xiaoyi,zm_yunjian,zm_yunxi,zm_yunxia,\
    zm_yunyang,em_santa";

/// `speaker_names` from the ONNX metadata of `model.int8.onnx` in
/// `kokoro-int8-multi-lang-v1_1.tar.bz2` (`n_speakers=103`), verbatim. Kokoro
/// v1.1 (`Kokoro-82M-v1.1-zh`) keeps three English voices, trained on an hour
/// each: `af_maple` and `af_sol` (American female) and `bf_vale` (British
/// female); the other 100 are Chinese (`zf_*`, `zm_*`).
const KOKORO_V1_1_SPEAKER_NAMES: &str = "\
    af_maple,af_sol,bf_vale,zf_001,zf_002,zf_003,zf_004,zf_005,zf_006,zf_007,zf_008,\
    zf_017,zf_018,zf_019,zf_021,zf_022,zf_023,zf_024,zf_026,zf_027,zf_028,zf_032,zf_036,\
    zf_038,zf_039,zf_040,zf_042,zf_043,zf_044,zf_046,zf_047,zf_048,zf_049,zf_051,zf_059,\
    zf_060,zf_067,zf_070,zf_071,zf_072,zf_073,zf_074,zf_075,zf_076,zf_077,zf_078,zf_079,\
    zf_083,zf_084,zf_085,zf_086,zf_087,zf_088,zf_090,zf_092,zf_093,zf_094,zf_099,zm_009,\
    zm_010,zm_011,zm_012,zm_013,zm_014,zm_015,zm_016,zm_020,zm_025,zm_029,zm_030,zm_031,\
    zm_033,zm_034,zm_035,zm_037,zm_041,zm_045,zm_050,zm_052,zm_053,zm_054,zm_055,zm_056,\
    zm_057,zm_058,zm_061,zm_062,zm_063,zm_064,zm_065,zm_066,zm_068,zm_069,zm_080,zm_081,\
    zm_082,zm_089,zm_091,zm_095,zm_096,zm_097,zm_098,zm_100";

/// One Kokoro release as sherpa-onnx packages it, with the speaker table its
/// model declares.
#[derive(Debug, PartialEq, Eq)]
pub struct KokoroRelease {
    /// Upstream release label, for messages (`"v1.1"`).
    pub version: &'static str,
    /// The sherpa-onnx archive directory names that carry this release. The
    /// fp32 and the int8 export of a release share one speaker table.
    pub model_dirs: &'static [&'static str],
    /// The voice Agent Harbor uses with this release when a config names
    /// neither a voice nor a speaker ID. It is one of the release's speakers.
    pub default_voice: &'static str,
    /// The model's `speaker_names` metadata value, verbatim: speaker names
    /// separated by commas, in speaker-ID order.
    speaker_names: &'static str,
}

/// Kokoro v1.0 (`Kokoro-82M`): 54 speakers across eight languages.
pub static KOKORO_V1_0: KokoroRelease = KokoroRelease {
    version: "v1.0",
    model_dirs: &["kokoro-multi-lang-v1_0", "kokoro-int8-multi-lang-v1_0"],
    default_voice: "af_heart",
    speaker_names: KOKORO_V1_0_SPEAKER_NAMES,
};

/// Kokoro v1.1 (`Kokoro-82M-v1.1-zh`): 103 speakers, English and Chinese.
/// Its default is `af_maple`, speaker 0: the American female voice closest to
/// v1.0's `af_heart`, and the sid sherpa-onnx's own v1.1 examples use.
pub static KOKORO_V1_1: KokoroRelease = KokoroRelease {
    version: "v1.1",
    model_dirs: &["kokoro-multi-lang-v1_1", "kokoro-int8-multi-lang-v1_1"],
    default_voice: "af_maple",
    speaker_names: KOKORO_V1_1_SPEAKER_NAMES,
};

/// Every Kokoro release whose speaker table Agent Harbor knows.
pub static KOKORO_RELEASES: &[&KokoroRelease] = &[&KOKORO_V1_0, &KOKORO_V1_1];

/// The table a Kokoro model resolves voice names against when its directory
/// names no release in [`KOKORO_RELEASES`] (a renamed or custom directory).
/// v1.0 is the table every Kokoro voice name resolved against before the
/// releases were told apart, so such configs keep resolving as they did.
pub static KOKORO_FALLBACK_RELEASE: &KokoroRelease = &KOKORO_V1_0;

impl KokoroRelease {
    /// The release of a configured Kokoro `model`: either a sherpa-onnx
    /// archive directory (`.../kokoro-int8-multi-lang-v1_1`) or a file in one
    /// (`.../kokoro-int8-multi-lang-v1_0/model.int8.onnx`). `None` when
    /// neither the path nor its parent is a directory name a known release
    /// ships under.
    pub fn for_model_path(model: &Path) -> Option<&'static KokoroRelease> {
        let claimed_by = |path: &Path| {
            let name = path.file_name()?.to_str()?;
            KOKORO_RELEASES
                .iter()
                .copied()
                .find(|release| release.model_dirs.contains(&name))
        };
        claimed_by(model).or_else(|| model.parent().and_then(claimed_by))
    }

    /// The release's speaker names, in speaker-ID order.
    pub fn speakers(&self) -> impl Iterator<Item = &'static str> {
        self.speaker_names.split(',')
    }

    /// How many speakers the release has (its model's `n_speakers`).
    pub fn speaker_count(&self) -> usize {
        self.speakers().count()
    }

    /// The speaker ID of `voice`, or `None` when the release has no speaker
    /// of that name.
    pub fn speaker_id(&self, voice: &str) -> Option<i32> {
        self.speakers()
            .position(|name| name == voice)
            .and_then(|index| i32::try_from(index).ok())
    }

    /// The name of speaker `speaker_id`, or `None` when the release has no
    /// such speaker.
    pub fn speaker_name(&self, speaker_id: i32) -> Option<&'static str> {
        usize::try_from(speaker_id).ok().and_then(|index| self.speakers().nth(index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn speaker_tables_match_the_models_n_speakers_and_are_unique() {
        // The counts are the `n_speakers` metadata values, and the
        // `voices.bin` sizes divided by one 510x1x256 float32 style
        // embedding (28 200 960 and 53 790 720 bytes).
        for (release, n_speakers) in [(&KOKORO_V1_0, 54), (&KOKORO_V1_1, 103)] {
            assert_eq!(release.speaker_count(), n_speakers, "{}", release.version);
            let unique: BTreeSet<&str> = release.speakers().collect();
            assert_eq!(
                unique.len(),
                n_speakers,
                "{} has duplicates",
                release.version
            );
            assert!(
                release.speakers().all(|name| !name.is_empty() && name.trim() == name),
                "{} has a blank or padded speaker name",
                release.version
            );
        }
    }

    #[test]
    fn each_release_default_voice_is_one_of_its_speakers() {
        for release in KOKORO_RELEASES {
            assert!(
                release.speaker_id(release.default_voice).is_some(),
                "{} default voice {} is not one of its speakers",
                release.version,
                release.default_voice
            );
        }
    }

    #[test]
    fn v1_0_and_v1_1_do_not_share_speaker_ids() {
        // The bug this table fixes: a v1.0 voice name resolved against the
        // v1.1 model. Speaker 3 is af_heart in v1.0 and zf_001 in v1.1.
        assert_eq!(KOKORO_V1_0.speaker_id("af_heart"), Some(3));
        assert_eq!(KOKORO_V1_0.speaker_name(3), Some("af_heart"));
        assert_eq!(KOKORO_V1_1.speaker_id("af_heart"), None);
        assert_eq!(KOKORO_V1_1.speaker_name(3), Some("zf_001"));
        assert_eq!(KOKORO_V1_1.speaker_id("af_maple"), Some(0));
        assert_eq!(KOKORO_V1_1.speaker_id("af_sol"), Some(1));
        assert_eq!(KOKORO_V1_1.speaker_id("bf_vale"), Some(2));
        assert_eq!(KOKORO_V1_1.speaker_name(102), Some("zm_100"));
        assert_eq!(KOKORO_V1_1.speaker_name(103), None);
        assert_eq!(KOKORO_V1_1.speaker_name(-1), None);
        assert_eq!(KOKORO_V1_0.speaker_name(53), Some("em_santa"));
    }

    #[test]
    fn release_is_told_from_the_archive_directory_or_a_file_in_it() {
        let cases = [
            (
                "resources/voice-models/sherpa/tts/kokoro-int8-multi-lang-v1_1",
                Some("v1.1"),
            ),
            ("/models/kokoro-multi-lang-v1_1/", Some("v1.1")),
            (
                "/models/kokoro-int8-multi-lang-v1_0/model.int8.onnx",
                Some("v1.0"),
            ),
            ("/models/kokoro-multi-lang-v1_0/model.onnx", Some("v1.0")),
            ("/models/kokoro-int8-multi-lang-v1_2", None),
            ("/models/kokoro/model.onnx", None),
            ("", None),
        ];
        for (path, expected) in cases {
            let found = KokoroRelease::for_model_path(Path::new(path)).map(|r| r.version);
            assert_eq!(found, expected, "model path {path:?}");
        }
    }

    #[test]
    fn every_archive_directory_is_claimed_by_exactly_one_release() {
        let mut seen = BTreeSet::new();
        for release in KOKORO_RELEASES {
            for dir in release.model_dirs {
                assert!(seen.insert(*dir), "{dir} is claimed twice");
            }
        }
    }
}

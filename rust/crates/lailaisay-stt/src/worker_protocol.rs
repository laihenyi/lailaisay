//! Private line-delimited protocol. stdout is reserved for replies; diagnostics use stderr.
use crate::Transcript;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub samples: Vec<f32>,
    pub language: Option<String>,
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_beam_rescore: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SegmentConfidence {
    #[serde(default, alias = "avgProb", skip_serializing_if = "Option::is_none")]
    pub mean_prob: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_prob: Option<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncertain_spans: Vec<lailaisay_core::UncertainSpan>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Ready {
        device: String,
    },
    Transcript {
        text: String,
        language: Option<String>,
        segments: Vec<(String, f64, f64)>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        segment_confidence: Vec<SegmentConfidence>,
    },
    Error(String),
}

impl From<Transcript> for Reply {
    fn from(t: Transcript) -> Self {
        let mut segments = Vec::with_capacity(t.segments.len());
        let mut segment_confidence = Vec::with_capacity(t.segments.len());
        let mut any_conf = false;
        for s in t.segments {
            if s.mean_prob.is_some() || s.min_prob.is_some() || !s.uncertain_spans.is_empty() {
                any_conf = true;
            }
            segments.push((s.text, s.start, s.end));
            segment_confidence.push(SegmentConfidence {
                mean_prob: s.mean_prob,
                min_prob: s.min_prob,
                uncertain_spans: s.uncertain_spans,
            });
        }
        if !any_conf {
            segment_confidence.clear();
        }
        Self::Transcript {
            text: t.text,
            language: t.language,
            segments,
            segment_confidence,
        }
    }
}

impl Reply {
    pub fn transcript(self) -> crate::Result<Transcript> {
        match self {
            Self::Transcript {
                text,
                language,
                segments,
                segment_confidence,
            } => Ok(Transcript {
                text,
                language,
                segments: segments
                    .into_iter()
                    .enumerate()
                    .map(|(i, (text, start, end))| {
                        let seg = lailaisay_core::TranscriptionSegment::new(text, start, end);
                        if let Some(c) = segment_confidence.get(i) {
                            seg.with_confidence(
                                c.mean_prob,
                                c.min_prob,
                                c.uncertain_spans.clone(),
                            )
                        } else {
                            seg
                        }
                    })
                    .collect(),
            }),
            Self::Error(e) => Err(crate::SttError::Whisper(e)),
            Self::Ready { .. } => Err(crate::SttError::Whisper(
                "unexpected worker ready message".into(),
            )),
        }
    }
}

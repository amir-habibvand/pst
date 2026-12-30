//! Text recognition with Apple's Vision framework. It runs on this Mac only.
use anyhow::{Result, anyhow};
use objc2::{AnyThread, ClassType, rc::autoreleasepool};
use objc2_foundation::{NSArray, NSData, NSDictionary};
use objc2_vision::*;

pub fn recognize(png: &[u8]) -> Result<String> {
    autoreleasepool(|_| {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        request.setAutomaticallyDetectsLanguage(true);
        let handler =
            VNImageRequestHandler::initWithData_options(VNImageRequestHandler::alloc(), &NSData::with_bytes(png), &NSDictionary::new());
        let base: &VNRequest = request.as_super().as_super();
        handler.performRequests_error(&NSArray::from_slice(&[base])).map_err(|e| anyhow!("text recognition failed: {e}"))?;
        let mut lines = vec![];
        for o in request.results().iter().flat_map(|r| r.iter()) {
            if let Some(t) = o.topCandidates(1).firstObject() {
                lines.push(t.string().to_string());
            }
        }
        Ok(lines.join("\n"))
    })
}

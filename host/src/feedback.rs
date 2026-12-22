//! The RTCP interceptor that hands the viewer's keyframe requests and receiver reports to the session.

use std::collections::VecDeque;
use std::time::Instant;

use rtc::interceptor::{Attribute, Interceptor, Packet, StreamInfo, TaggedPacket};
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtcp::receiver_report::ReceiverReport;
use rtc::sansio::Protocol;

/// Passes the viewer's RTCP that the session acts on up to it: keyframe requests (PLI/FIR, answered
/// with an IDR), and receiver reports (bandwidth adaptation, docs/ARCHITECTURE.md §3.15).
/// webrtc-rs ends inbound RTCP at the end of the interceptor chain unless an interceptor marks it
/// `DeliverToApplication`; this one sits last (FEEDBACK_SLOT) and marks only those.
#[derive(Default)]
pub(crate) struct ViewerFeedback {
    pub(crate) read: VecDeque<TaggedPacket>,
    pub(crate) write: VecDeque<TaggedPacket>,
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for ViewerFeedback {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, mut msg: TaggedPacket) -> Result<(), Self::Error> {
        if let Packet::Rtcp(packets) = &mut msg.message.packet {
            packets.retain(|p| {
                let p = p.as_any();
                p.is::<PictureLossIndication>() || p.is::<FullIntraRequest>() || p.is::<ReceiverReport>()
            });
            if packets.is_empty() {
                return Ok(()); // NACKs, SDES...: the interceptors before us already acted on them
            }
            msg.message.add(Attribute::DeliverToApplication);
        }
        self.read.push_back(msg);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<TaggedPacket> {
        self.read.pop_front()
    }

    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        self.write.push_back(msg);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<TaggedPacket> {
        self.write.pop_front()
    }
}

impl Interceptor for ViewerFeedback {
    fn bind_local_stream(&mut self, _: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _: &StreamInfo) {}
}

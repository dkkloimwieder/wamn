//! The platform's closed vocabulary for observed host service outcomes.

/// What the platform observes about one effect.
///
/// A refusal before dispatch describes the effect alone. An earlier command
/// can have committed. A timeout means that the answer missed the deadline.
/// The outcome of the remote request is unknown in that case.
///
/// [`Self::EffectUncertain`] marks a dispatched attempt with no recorded
/// outcome. [`Self::ResponseLost`] marks an effect that the remote service
/// confirms, with a response body that fails to reach the guest.
///
/// See `docs/architecture/execution.md#results-and-effects`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectOutcome {
    /// The platform declined the effect and sent nothing.
    RefusedBeforeDispatch,
    /// The far side answered. A refusal inside that answer is still an answer.
    Responded,
    /// The request went out and the deadline elapsed with no answer.
    Timeout,
    /// The effect was abandoned before it settled.
    Cancelled,
    /// The platform sent an attempt and recorded no outcome for it.
    ///
    /// See `docs/architecture/execution.md#results-and-effects`.
    EffectUncertain,
    /// The far side acted and its response did not arrive.
    ///
    /// The status line and headers confirm that the far side acted. The body did not
    /// reach the guest. The remedy is to RE-READ the result, never to resend
    /// the request, which is what separates this word from
    /// [`Self::EffectUncertain`].
    ResponseLost,
}

impl EffectOutcome {
    /// The frozen attribute value one outcome is recorded as.
    ///
    /// A trace reader matches these six strings, so a rename breaks every
    /// saved query written against them.
    pub const fn label(self) -> &'static str {
        match self {
            Self::RefusedBeforeDispatch => "refused-before-dispatch",
            Self::Responded => "responded",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::EffectUncertain => "effect-uncertain",
            Self::ResponseLost => "response-lost",
        }
    }
}

impl std::fmt::Display for EffectOutcome {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

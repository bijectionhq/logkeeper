use super::wire::Request;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Traffic {
    Commit,
    Takeover,
    Background,
}

impl Traffic {
    pub(super) const COUNT: usize = 3;

    pub(super) fn of(request: &Request) -> Self {
        if let Request::Envelope(requests) = request {
            return requests
                .iter()
                .map(Self::single)
                .max()
                .unwrap_or(Self::Background);
        }
        Self::single(request)
    }

    fn single(request: &Request) -> Self {
        match request {
            Request::Append { .. }
            | Request::StageOriginal { .. }
            | Request::SampleClock { .. }
            | Request::Check { .. }
            | Request::HeadShare { .. } => Self::Commit,
            Request::Create { .. }
            | Request::Join { .. }
            | Request::Seal { .. }
            | Request::Prepare { .. }
            | Request::Sync { .. }
            | Request::Recover { .. }
            | Request::FinishPublication { .. } => Self::Takeover,
            _ => Self::Background,
        }
    }
}

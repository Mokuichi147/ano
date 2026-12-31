//! Whose turn it is on the voice page. The microphone and the speaker take
//! turns: iOS does not let the app hear and speak at once here.

/// What the voice page is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The user speaks.
    Listening,
    /// The user has finished, and the last words are being settled.
    Settling,
    /// The agent works on what was said.
    Working,
    /// The reply is read aloud.
    Speaking,
    /// An approval waits, which is not given by voice.
    Asking,
    /// Nothing goes on until the user says so.
    Paused,
}

/// How the conversation stands.
#[derive(Debug, Clone, Copy, Default)]
pub struct Now {
    /// What was said is still to be answered.
    pub busy: bool,
    pub speaking: bool,
    pub asking: bool,
}

/// What listening ended with.
#[derive(Debug, PartialEq, Eq)]
pub enum Heard<'a> {
    Words(&'a str),
    /// Nothing was said for a while.
    Silence,
    /// It was taken away: by a call, by a missing permission.
    Failed,
}

impl Phase {
    /// The microphone is on or about to be let go.
    pub fn hears(self) -> bool {
        matches!(self, Self::Listening | Self::Settling)
    }

    /// Where `now` leads to. The user's turn and a pause last until they
    /// end by themselves.
    pub fn follow(self, now: Now) -> Self {
        if self.hears() || self == Self::Paused {
            self
        } else if now.asking {
            Self::Asking
        } else if now.speaking {
            Self::Speaking
        } else {
            Self::Working
        }
    }

    /// The agent has nothing more to do or say: the user's turn, once it
    /// stays so for a moment.
    pub fn is_over(self, now: Now) -> bool {
        self.follow(now) == Self::Working && !now.busy
    }

    /// After listening. Silence while the agent still works or speaks goes
    /// back to that; otherwise the page would listen to an empty room for
    /// good. After a failure it would only fail again.
    pub fn after(heard: &Heard, now: Now) -> Self {
        match heard {
            Heard::Words(_) => Self::Working,
            Heard::Silence if now.busy || now.speaking => Self::Working.follow(now),
            Heard::Silence | Heard::Failed => Self::Paused,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REST: Now = Now {
        busy: false,
        speaking: false,
        asking: false,
    };
    const BUSY: Now = Now { busy: true, ..REST };
    const SPEAKING: Now = Now {
        speaking: true,
        ..REST
    };

    #[test]
    fn a_reply_is_waited_for_heard_out_and_answered() {
        let phase = Phase::after(&Heard::Words("やあ"), BUSY);
        assert_eq!(phase, Phase::Working);
        assert!(!phase.is_over(BUSY));
        // The turn has ended, but not what is read of it.
        let phase = phase.follow(SPEAKING);
        assert_eq!(phase, Phase::Speaking);
        assert!(!phase.is_over(SPEAKING));
        assert!(phase.is_over(REST));
    }

    #[test]
    fn a_turn_with_nothing_to_read_gives_the_word_back() {
        assert!(Phase::Working.is_over(REST));
    }

    #[test]
    fn between_two_sentences_it_does_not_listen() {
        let phase = Phase::Speaking.follow(BUSY);
        assert_eq!(phase, Phase::Working);
        assert!(!phase.is_over(BUSY));
    }

    #[test]
    fn the_agent_does_not_cut_in() {
        let now = Now {
            asking: true,
            ..SPEAKING
        };
        for phase in [Phase::Listening, Phase::Settling, Phase::Paused] {
            assert_eq!(phase.follow(now), phase);
            assert!(!phase.is_over(REST));
        }
    }

    #[test]
    fn an_approval_comes_first_and_ends() {
        let asking = Now {
            asking: true,
            ..BUSY
        };
        let phase = Phase::Working.follow(asking);
        assert_eq!(phase, Phase::Asking);
        assert!(!phase.is_over(asking));
        assert_eq!(phase.follow(BUSY), Phase::Working);
    }

    #[test]
    fn silence_and_failures_do_not_listen_again_and_again() {
        assert_eq!(Phase::after(&Heard::Silence, REST), Phase::Paused);
        assert_eq!(Phase::after(&Heard::Silence, SPEAKING), Phase::Speaking);
        assert_eq!(Phase::after(&Heard::Failed, BUSY), Phase::Paused);
    }
}

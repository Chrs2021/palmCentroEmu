//! Voice calls as the CDMA network gives them to the Centro's radio: one traffic channel, on
//! which the parties change. Hold, call waiting and three-way calling are all done with flash
//! (call command 3): the phone keeps its own view of the calls and the radio only reports what
//! the network did. This module is the radio's side of that: it follows the parties, says which
//! call manager events go to the phone (`Act::Cm`) and reports each party to the host in the
//! line format of the Windows Mobile modem's control socket (`Act::Host`, `call id= status=
//! cause= dir= number=`), so titan-ims's bridge can follow the calls.
//!
//! Party status, as the bridge counts them: 1 dialing, 2 alerting, 3 active, 4 held, 5 waiting,
//! 6 incoming, 0 released (cause 16, normal clearing).
//!
//! The network's view (CDMA, IS-2000 flash with information):
//! * call waiting: a second caller arrives as caller ID on the call that is up; a flash answers
//!   them and puts the first party on hold; each later flash swaps the two;
//! * three-way: an empty flash puts the party on hold and gives dial tone, a flash with the
//!   number dials the third (the Phone app's Add Call sends both); a flash then joins all
//!   three; another drops the last one added. The phone counts the third party connected at
//!   the second flash's SUPS: no event says when it answers;
//! * a party hanging up is not signalled to a CDMA phone while the channel stays: only the
//!   host hears of it;
//! * the phone hanging up ends the traffic channel: every party goes, and a caller still waiting
//!   rings as a new call.

/// What the radio should do: a call manager event to the phone (0x0D/event, voice, with the
/// number for caller ID and dialing), or a line for the host's watchers.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Cm { event: u16, number: Option<String> },
    Host(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum St {
    Dialing = 1,
    Active = 3,
    Held = 4,
    Waiting = 5,
    Incoming = 6,
}

#[derive(Clone, Debug)]
pub struct Party {
    pub id: u32,
    pub number: String,
    pub out: bool,
    pub st: St,
}

pub const EV_ORIG: u16 = 0;
pub const EV_END: u16 = 3;
/// the network took a flash (CM_CALL_EVENT_SUPS): completes the phone's pending request
pub const EV_SUPS: u16 = 4;
pub const EV_INCOM: u16 = 5;
pub const EV_CONNECT: u16 = 6;
pub const EV_CALLER_ID: u16 = 10;

#[derive(Default)]
pub struct Voice {
    pub parties: Vec<Party>,
    next_id: u32,
    /// the parties are joined (three-way)
    pub conference: bool,
    /// a third party was dialled with a flash and not yet joined
    three_way: bool,
    /// an empty flash put the call on hold for a third party's number (the network's dial
    /// tone); the next flash carries the number
    leg_open: bool,
    /// when the far end of a dialled party picks up (guest ms), unless told sooner
    answer_at: Option<u64>,
    answer_after_ms: u64,
    acts: Vec<Act>,
}

impl Voice {
    pub fn new(answer_after_ms: u64) -> Voice {
        Voice { next_id: 1, answer_after_ms, ..Default::default() }
    }

    pub fn take(&mut self) -> Vec<Act> {
        std::mem::take(&mut self.acts)
    }

    pub fn busy(&self) -> bool {
        !self.parties.is_empty()
    }

    /// The phone's own hold (CDMA has no network hold: the Phone app mutes the call both ways
    /// with audio command 09/0002, 1 on, 0 off): the one party is reported held or active, so
    /// a bridge can hold the real call. Ignored with two parties (the flash decides those).
    pub fn local_hold(&mut self, on: bool) {
        if self.parties.len() == 1 {
            let st = self.parties[0].st;
            if on && st == St::Active {
                self.set(0, St::Held);
            } else if !on && st == St::Held {
                self.set(0, St::Active);
            }
        }
    }

    /// A party is talking (DTMF then goes to the far end).
    pub fn talking(&self) -> bool {
        self.parties.iter().any(|p| p.st == St::Active)
    }

    fn cm(&mut self, event: u16, number: Option<&str>) {
        self.acts.push(Act::Cm { event, number: number.map(str::to_string) });
    }

    fn report(&mut self, i: usize) {
        let p = &self.parties[i];
        let line = format!("call id={} status={} cause=0 dir={} number={}", p.id, p.st as u8, if p.out { "out" } else { "in" }, p.number);
        self.acts.push(Act::Host(line));
    }

    fn released(&mut self, p: &Party) {
        let line = format!("call id={} status=0 cause=16 dir={} number={}", p.id, if p.out { "out" } else { "in" }, p.number);
        self.acts.push(Act::Host(line));
    }

    fn set(&mut self, i: usize, st: St) {
        if self.parties[i].st != st {
            self.parties[i].st = st;
            self.report(i);
        }
    }

    fn add(&mut self, number: &str, out: bool, st: St) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        self.parties.push(Party { id, number: number.to_string(), out, st });
        let i = self.parties.len() - 1;
        self.report(i);
        i
    }

    fn find(&self, st: St) -> Option<usize> {
        self.parties.iter().position(|p| p.st == st)
    }

    /// The channel is gone: every party released, END to the phone (the TIL's END handler
    /// ends all its voice calls; CDMA has no per-party release).
    fn end_all(&mut self) {
        for p in std::mem::take(&mut self.parties) {
            self.released(&p);
        }
        self.conference = false;
        self.three_way = false;
        self.leg_open = false;
        self.answer_at = None;
        self.cm(EV_END, None);
    }

    /// One party goes while the channel stays: the network does not tell a CDMA phone (an END
    /// would end every call it shows), so only the host hears of it; the one left is the call.
    fn drop_party(&mut self, i: usize) {
        let p = self.parties.remove(i);
        self.released(&p);
        if p.st == St::Dialing {
            self.answer_at = None;
        }
        self.conference = false;
        self.three_way = false;
        if self.parties.len() == 1 && self.parties[0].st == St::Held {
            self.set(0, St::Active);
        }
    }

    // ---- the network's side (host lines) ----

    /// Someone calls: a new call, or, with one up, call waiting (caller ID on the call).
    pub fn incoming(&mut self, number: &str) -> Result<(), &'static str> {
        if self.parties.iter().any(|p| p.st == St::Waiting || p.st == St::Incoming) {
            return Err("a call is already ringing");
        }
        if self.parties.len() >= 3 {
            return Err("no room for another party");
        }
        if self.parties.is_empty() {
            self.add(number, false, St::Incoming);
            self.cm(EV_INCOM, Some(number));
            self.cm(EV_CALLER_ID, Some(number));
        } else {
            // call waiting: caller ID on the call that is up
            self.add(number, false, St::Waiting);
            self.cm(EV_CALLER_ID, Some(number));
        }
        Ok(())
    }

    /// The far end of a dialled party picks up.
    pub fn far_answer(&mut self) -> Result<(), &'static str> {
        let Some(i) = self.find(St::Dialing) else { return Err("no call dialing") };
        self.answer_at = None;
        self.set(i, St::Active);
        // CONNECT for the call; the network says nothing of a three-way leg answering (the
        // phone counts it connected at the flash's SUPS)
        if self.parties.len() == 1 {
            self.cm(EV_CONNECT, None);
        }
        Ok(())
    }

    /// The far end hangs up: one party (by number) or, without one, the call.
    pub fn far_hangup(&mut self, number: Option<&str>) -> Result<(), &'static str> {
        if self.parties.is_empty() {
            return Err("no call");
        }
        let i = match number {
            Some(n) => match self.parties.iter().position(|p| p.number == n) {
                Some(i) => i,
                None => return Err("no such party"),
            },
            None => {
                self.end_all();
                return Ok(());
            }
        };
        if self.parties.len() == 1 {
            self.end_all();
        } else {
            self.drop_party(i);
        }
        Ok(())
    }

    // ---- the phone's side (call commands) ----

    /// Originate (command 0).
    pub fn dial(&mut self, number: &str, now: u64) {
        if !self.parties.is_empty() {
            // a second originate while a call is up is the phone's own business (it flashes
            // for a third party); keep the call
            return;
        }
        self.add(number, true, St::Dialing);
        self.cm(EV_ORIG, Some(number));
        self.answer_at = now.checked_add(self.answer_after_ms);
    }

    /// Answer (command 1).
    pub fn answer(&mut self) {
        if let Some(i) = self.find(St::Incoming) {
            self.set(i, St::Active);
            self.cm(EV_CONNECT, None);
        }
    }

    /// End (command 2): the traffic channel goes. A caller still waiting rings anew.
    pub fn end(&mut self) {
        if self.parties.is_empty() {
            return;
        }
        let waiting = self.find(St::Waiting).map(|i| self.parties[i].number.clone());
        if let Some(n) = &waiting {
            self.parties.retain(|p| &p.number != n || p.st != St::Waiting);
        }
        self.end_all();
        if let Some(n) = waiting {
            let _ = self.incoming(&n);
        }
    }

    /// Flash (command 3), with a number for a third party. The network's SUPS event confirms
    /// it first (the phone's request waits for it).
    pub fn flash(&mut self, number: Option<&str>, now: u64) {
        if self.parties.is_empty() {
            return;
        }
        self.cm(EV_SUPS, None);
        self.flash_parties(number, now);
    }

    fn flash_parties(&mut self, number: Option<&str>, now: u64) {
        if let Some(n) = number.filter(|n| !n.is_empty()) {
            // three-way: the party is held, the third one dialled
            if self.parties.len() >= 3 || self.parties.is_empty() {
                return;
            }
            if let Some(i) = self.find(St::Active) {
                self.set(i, St::Held);
            }
            self.add(n, true, St::Dialing);
            self.three_way = true;
            self.leg_open = false;
            self.answer_at = now.checked_add(self.answer_after_ms);
            return;
        }
        if self.parties.len() == 1 && self.find(St::Waiting).is_none() {
            // one party: hold it for a third party's number, or (a second empty flash)
            // take it back
            if self.leg_open {
                self.leg_open = false;
                self.set(0, St::Active);
            } else if self.parties[0].st == St::Active {
                self.leg_open = true;
                self.set(0, St::Held);
            }
            return;
        }
        if let Some(w) = self.find(St::Waiting) {
            // answer the waiting caller, the other party held
            if let Some(a) = self.find(St::Active) {
                self.set(a, St::Held);
            }
            self.set(w, St::Active);
            return;
        }
        if self.three_way && self.parties.len() == 2 {
            // join the three-way call (a party still ringing joins when it answers)
            if let Some(h) = self.find(St::Held) {
                self.set(h, St::Active);
            }
            self.three_way = false;
            self.conference = true;
            self.acts.push(Act::Host("conference on=1".into()));
            return;
        }
        if self.conference && self.parties.len() >= 2 {
            // drop the last party added
            let p = self.parties.pop().unwrap();
            self.released(&p);
            self.conference = false;
            self.acts.push(Act::Host("conference on=0".into()));
            return;
        }
        if self.parties.len() == 2 {
            // swap between the two
            if let (Some(a), Some(h)) = (self.find(St::Active), self.find(St::Held)) {
                self.set(a, St::Held);
                self.set(h, St::Active);
            }
        }
    }

    /// The far end of a dialled party answers on its own after `answer_after_ms`.
    pub fn tick(&mut self, now: u64) {
        if self.answer_at.is_some_and(|t| t <= now) {
            let _ = self.far_answer();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(v: &mut Voice) -> Vec<String> {
        v.take().into_iter().filter_map(|a| if let Act::Host(l) = a { Some(l) } else { None }).collect()
    }

    fn cm(v: &mut Voice) -> Vec<u16> {
        v.take().into_iter().filter_map(|a| if let Act::Cm { event, .. } = a { Some(event) } else { None }).collect()
    }

    #[test]
    fn call_waiting_answer_swap_and_end() {
        let mut v = Voice::new(3000);
        v.incoming("5550001").unwrap();
        assert_eq!(cm(&mut v), [EV_INCOM, EV_CALLER_ID]);
        v.answer();
        assert_eq!(host(&mut v), ["call id=1 status=3 cause=0 dir=in number=5550001"]);
        // a second caller: caller ID only
        v.incoming("5550002").unwrap();
        let a = v.take();
        assert_eq!(a[0], Act::Host("call id=2 status=5 cause=0 dir=in number=5550002".into()));
        assert_eq!(a[1], Act::Cm { event: EV_CALLER_ID, number: Some("5550002".into()) });
        // flash: answer the waiting one
        v.flash(None, 0);
        assert_eq!(host(&mut v), ["call id=1 status=4 cause=0 dir=in number=5550001", "call id=2 status=3 cause=0 dir=in number=5550002"]);
        // flash: swap
        v.flash(None, 0);
        assert_eq!(host(&mut v), ["call id=2 status=4 cause=0 dir=in number=5550002", "call id=1 status=3 cause=0 dir=in number=5550001"]);
        // the held party hangs up: the call goes on
        v.far_hangup(Some("5550002")).unwrap();
        assert_eq!(host(&mut v), ["call id=2 status=0 cause=16 dir=in number=5550002"]);
        assert_eq!(v.parties.len(), 1);
        v.end();
        assert!(cm(&mut v).contains(&EV_END));
    }

    #[test]
    fn three_way_join_and_drop() {
        let mut v = Voice::new(3000);
        v.dial("5551111", 0);
        assert_eq!(cm(&mut v), [EV_ORIG]);
        v.tick(3000);
        assert_eq!(cm(&mut v), [EV_CONNECT]);
        // Add Call: an empty flash (hold, dial tone), then one with the number; each SUPS
        v.flash(None, 3500);
        assert_eq!(v.take(), [Act::Cm { event: EV_SUPS, number: None }, Act::Host("call id=1 status=4 cause=0 dir=out number=5551111".into())]);
        v.flash(Some("5552222"), 4000);
        assert_eq!(v.take(), [Act::Cm { event: EV_SUPS, number: None }, Act::Host("call id=2 status=1 cause=0 dir=out number=5552222".into())]);
        // the third party answers: the host hears of it, the phone does not
        v.tick(7000);
        assert_eq!(v.take(), [Act::Host("call id=2 status=3 cause=0 dir=out number=5552222".into())]);
        v.flash(None, 8000);
        assert_eq!(host(&mut v), ["call id=1 status=3 cause=0 dir=out number=5551111", "conference on=1"]);
        assert!(v.conference);
        v.flash(None, 9000);
        assert_eq!(host(&mut v), ["call id=2 status=0 cause=16 dir=out number=5552222", "conference on=0"]);
    }

    #[test]
    fn ending_with_a_caller_waiting_rings_again() {
        let mut v = Voice::new(3000);
        v.incoming("5550001").unwrap();
        v.answer();
        v.incoming("5550002").unwrap();
        v.take();
        v.end();
        let a = v.take();
        assert!(a.contains(&Act::Cm { event: EV_END, number: None }));
        assert!(a.contains(&Act::Cm { event: EV_INCOM, number: Some("5550002".into()) }));
        assert_eq!(v.parties.len(), 1);
    }

    #[test]
    fn local_hold_reports_the_party() {
        let mut v = Voice::new(3000);
        v.incoming("5550009").unwrap();
        v.answer();
        v.take();
        v.local_hold(true);
        assert_eq!(host(&mut v), ["call id=1 status=4 cause=0 dir=in number=5550009"]);
        v.local_hold(false);
        assert_eq!(host(&mut v), ["call id=1 status=3 cause=0 dir=in number=5550009"]);
    }


    #[test]
    fn add_call_cancelled_and_one_party_hanging_up() {
        let mut v = Voice::new(3000);
        v.incoming("5550001").unwrap();
        v.answer();
        v.take();
        // an empty flash and a second one: the call is back
        v.flash(None, 0);
        v.flash(None, 0);
        assert_eq!(host(&mut v), ["call id=1 status=4 cause=0 dir=in number=5550001", "call id=1 status=3 cause=0 dir=in number=5550001"]);
        // three-way, joined while the third party still rings
        v.flash(None, 0);
        v.flash(Some("5550002"), 0);
        v.flash(None, 100);
        assert!(v.conference);
        v.tick(3000);
        v.take();
        // the third party hangs up: no END to the phone, the call goes on
        v.far_hangup(Some("5550002")).unwrap();
        let a = v.take();
        assert!(!a.iter().any(|x| matches!(x, Act::Cm { .. })));
        assert_eq!(v.parties.len(), 1);
        assert_eq!(v.parties[0].st, St::Active);
    }

}

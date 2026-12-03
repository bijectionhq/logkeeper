# Kernel holder decisions

Choice advances over a contiguous prefix of entries accepted by the segment
majority. A ticket needs publication as well as choice. A refused submission
sends no entries, and withholding applies to the whole suffix starting at the
first fenced entry.

The holder waits for a Promise majority on the successor before issuing Extend.
It switches only after publishing Extend on the predecessor. The successor
binds the predecessor's identity, frozen base, epoch floor, members and writer
scope. The holder permits only a Seal after a terminal link. The history Prefix
validates the Seal itself.

End issuance requires the exact record head. Custody mutation requests may
extend or release. Round events and publication maintain the existing ballot.

The progress measure orders remaining phases, the entry gap to the operation's
fixed target, and outstanding tickets. A phase change can reset the inner
components. Retries and waiting events can stutter.

import Logkeeper.Contract.Check
import Logkeeper.Contract.Guarantees
import Logkeeper.Contract.Refinement

namespace Logkeeper.Contract

private def limits : Limits := ⟨8, 4, 16⟩
private def a : Session := ⟨⟨11, .writer⟩, true⟩
private def b : Session := ⟨⟨12, .writer⟩, true⟩
private def c : Session := ⟨⟨13, .writer⟩, true⟩
private def repairer : Session := ⟨⟨14, .custody⟩, true⟩
private def reader : Session := ⟨⟨15, .writer⟩, false⟩

private def invoke (session : Session) (start finish : Nat) (op : Mut) (result : Response) : Call :=
  ⟨session, start, finish, .mut op, result⟩

private def observe (session : Session) (start finish : Nat) (op : Obs) (result : Response) : Call :=
  ⟨session, start, finish, .obs op, result⟩

private def base : History :=
  [invoke a 0 1 (.create 3) (.ok (.stream 3)),
   invoke a 2 3 (.seal 1 .none) (.ok (.position 0))]

private def one : History :=
  base ++ [invoke a 4 5 (.append 1 1 [[42]]) (.ok (.position 1))]

private def view (head : Lsn) (epoch : Epoch) (mine : Bool) (bytes : Nat) : View :=
  ⟨head, 1, some epoch, some .writer, mine, false, some bytes⟩

-- A lone record can exceed the batch byte limit.
#guard check limits (base ++
  [invoke a 4 5 (.append 1 1 [[1, 2, 3, 4, 5]]) (.ok (.position 1))])

-- A second handle cannot take the same epoch.
#guard !(check limits (base ++ [invoke b 4 5 (.seal 1 .none) (.ok (.position 0))]))

-- Guarded seals have the same externally visible fencing and head guarantees.
#guard check limits (one ++ [invoke b 6 7 (.seal 2 (.quiet 50)) (.ok (.position 1))])
#guard !(check limits (base ++ [invoke b 4 5 (.seal 1 (.quiet 50)) (.ok (.position 0))]))

-- The reply order rules out an Ok seal behind the acknowledged head.
#guard !(check limits (one ++ [invoke b 6 7 (.seal 2 .none) (.ok (.position 0))]))

-- A successful batch may expose its first record while still in flight.
#guard check limits (base ++
  [invoke a 4 9 (.append 1 1 [[42], [43]]) (.ok (.position 2)),
   observe a 6 7 (.head .linearizable) (.ok (.view (view 1 1 true 1)))])

-- An unavailable append can commit the first two records and omit its last.
#guard check limits (base ++
  [invoke a 4 5 (.append 1 1 [[42], [43], [44]]) (.err .unavailable),
   observe reader 6 7 (.read 1 3) (.ok (.page ⟨2, 1, false, [(1, [42]), (2, [43])]⟩))])
#guard !(check limits (base ++
  [invoke a 4 5 (.append 1 1 [[42], [43], [44]]) (.err .unavailable),
   observe reader 6 7 (.read 1 3) (.ok (.page ⟨2, 1, false, [(1, [42]), (2, [44])]⟩))]))

-- An in-flight higher seal can witness a fence even if it never takes effect.
#guard check limits (base ++
  [invoke b 4 9 (.seal 2 .none) (.err .unavailable),
   invoke repairer 5 10 (.seal 3 .none) (.err .unavailable),
   invoke a 6 8 (.append 1 1 [[42]]) (.err (.fenced 3 .custody))])
#guard !(check limits (base ++
  [invoke b 4 9 (.seal 2 .none) (.err .unavailable),
   invoke a 6 8 (.append 1 1 [[42]]) (.err (.fenced 3 .custody))]))

-- A still-unacknowledged higher seal may precede the adoption block.
#guard check limits (base ++
  [invoke a 4 5 (.append 1 1 [[42]]) (.err .unavailable),
   invoke b 6 7 (.seal 2 .none) (.err .unavailable),
   observe b 8 9 (.head .linearizable) (.ok (.view (view 0 2 true 0))),
   invoke c 10 11 (.seal 3 .none) (.ok (.position 1))])
#guard !(check limits (base ++
  [invoke a 4 5 (.append 1 1 [[42]]) (.err .unavailable),
   invoke b 6 7 (.seal 2 .none) (.ok (.position 0)),
   invoke c 8 9 (.seal 3 .none) (.ok (.position 1))]))

-- Redoing a trim cannot lower the floor.
#guard check limits (one ++
  [invoke a 6 7 (.trim 1 1) (.ok .unit),
   invoke a 8 9 (.trim 1 0) (.ok .unit),
   observe reader 10 11 (.read 1 1) (.err (.trimmed 2))])

-- End preserves bytes, allows a higher seal, then permits trimming.
#guard check limits (one ++
  [invoke a 6 7 (.endStream 1 1) (.ok .unit),
   invoke a 8 9 (.append 1 1 [[42]]) (.ok (.position 1)),
   invoke b 10 11 (.seal 2 .none) (.ok (.position 1)),
   invoke b 12 13 (.trim 2 1) (.ok .unit),
   invoke a 14 15 (.create 3) (.err (.ended 1))])
#guard !(check limits (one ++
  [invoke a 6 7 (.endStream 1 1) (.ok .unit),
   invoke a 8 9 (.append 1 2 [[43]]) (.ok (.position 2))]))

-- An identical retry is epoch-sensitive even if all of its bytes match.
#guard check limits (one ++
  [invoke b 6 7 (.seal 2 .none) (.ok (.position 1)),
   invoke b 8 9 (.append 2 1 [[42]]) (.err (.conflict 1))])

-- Views distinguish advisory reader accounting from exact holder accounting.
#guard check limits (one ++
  [observe reader 6 7 (.head .linearizable) (.ok (.view (view 1 1 false 99)))])
#guard !(check limits (one ++
  [observe a 6 7 (.head .linearizable) (.ok (.view (view 1 1 true 99)))]))
#guard !(check limits (one ++
  [observe reader 6 7 (.head .acknowledged) (.ok (.view (view 2 1 false 0)))]))

-- Unauthorized mutations leave the state available for the authorized writer.
#guard check limits (base ++
  [invoke reader 4 5 (.append 1 1 [[42]]) (.err .unauthorized),
   invoke a 6 7 (.append 1 1 [[43]]) (.ok (.position 1))])

end Logkeeper.Contract

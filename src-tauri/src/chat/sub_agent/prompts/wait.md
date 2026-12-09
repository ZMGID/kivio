Wait only when blocked with nothing else to do.
Blocks on background subagent jobs you started (up to 4m) or an owed reply; returns as soon as a job settles or a reply arrives.
Nothing you started running and no reply owed? Returns at once; so does a wait on an agent that is idle or waiting on you.
- Wait only on your own jobs or an owed reply; never wait for messages nobody owes you.
- Agent you wait on is waiting on you? Answer it first.
- Result in while other jobs still run? Act on it before waiting again.
- Elapsed with nothing new and nothing else left? Call `wait` right away with no other tool call (blocks up to 4m).
Results and messages auto-deliver. NEVER poll while work remains.

---
name: memory-recall
description: Recall past entries from the project's MEMORY.md log; use for any question about something the project recorded — a decision, date, command, name, version or incident — even if it reads like general knowledge. Load this skill before searching or reading MEMORY.md.
---

# Memory recall

`MEMORY.md` is a ~600 KB log with one entry per line. Reading it directly
(`read`, `cat`, `head`, `tail`) or a broad `grep` over it overflows the
tool-output cap and fails the task. Recall only through the paged commands.

1. Search the index, one command per try:
   `host-lifecycle memory index --query "<word>" --limit 20`
   The query is a case-insensitive phrase over each entry's title, date or id,
   so pass ONE word, never the whole question. Choose the question's rarest
   distinctive word, written as the log would write it: a command, tool, file,
   product or feature name. A word naming the thing asked for (a name, number
   or group) is rarely in a title; prefer words describing the event.
2. If nothing is found, or no listed title answers the question, retry with a
   different single word: the question's next distinctive word, a shorter form
   of the first (drop its ending), or a date from the question written as
   `2026-11-26`. Try at most three words. Never give up after one empty
   result, and never answer from your own knowledge.
3. Read the entry whose title matches the question, copying its id exactly:
   `host-lifecycle memory read <id>`
   The index line is only a preview; the exact answer is in the entry. A read
   returns at most 8 KiB. If it ends with `[next offset N of M bytes]` and the
   answer was not in the slice, continue with
   `host-lifecycle memory read <id> --offset <N>`.
4. Stop as soon as the answer is in hand and do not pull more entries. Reply
   from that entry: name its date and copy names, commands and identifiers
   exactly as written. If the question asks for two things, give both.
5. If bash reports "read-only inspection only", one word of your command
   matched a forbidden command name (for example the word `env`); retry with a
   different query word instead of repeating the same command.

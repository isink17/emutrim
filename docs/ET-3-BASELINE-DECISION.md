# ET-3 Windows Emulator baseline decision

| Candidate | Existing evidence | Current decision |
| --- | --- | --- |
| Stable 37.1.11 | Known WHPX failures | Retain as a failure comparator. |
| Beta 37.2.11.0 build 16416033 | Prior successful reset evidence | Provisional testing approval only. |
| Beta 37.2.12.0 build 16428233 | Owner approved exact executable identity for one packaged CONTROL lifecycle | Provisional test candidate only; not an official release baseline. |

No official release baseline has been selected. Every acceptance plan must name an exact baseline identity; an omitted or unknown identity blocks runtime execution. The 0.7.0 `PROVISIONAL_DEVELOPMENT_PACKAGE` supports this one authorized test and remains distinct from the eventual four-file public release ZIP.

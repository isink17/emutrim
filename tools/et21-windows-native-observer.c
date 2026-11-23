#define _WIN32_WINNT 0x0601
#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <wchar.h>

// ponytail: 4096 Job members; fail closed and raise only if observed topology reaches the cap.
#define ET21_MAX_JOB_PROCESS_IDS 4096u

static int invalid(void) { fwprintf(stderr, L"invalid arguments\n"); return 2; }
static int parse_u64(const wchar_t *text, uint64_t *value) {
    wchar_t *end = NULL;
    unsigned long long parsed;
    if (!text || !*text || *text == L'-') return 0;
    parsed = _wcstoui64(text, &end, 10);
    if (!end || *end) return 0;
    *value = (uint64_t)parsed;
    return 1;
}
static int valid_generation(const wchar_t *s) {
    if (!s || wcslen(s) != 32) return 0;
    for (int i = 0; i < 32; i++)
        if (!((s[i] >= L'0' && s[i] <= L'9') || (s[i] >= L'a' && s[i] <= L'f'))) return 0;
    return 1;
}
static HANDLE open_job(const wchar_t *generation) {
    wchar_t name[64];
    if (swprintf_s(name, _countof(name), L"Local\\EmuTrim-v1-%ls", generation) < 0) return NULL;
    return OpenJobObjectW(JOB_OBJECT_QUERY, FALSE, name);
}
static int job_fields(const wchar_t *generation, HANDLE process, int *member, DWORD *active, int *absent) {
    HANDLE job = open_job(generation);
    if (!job) {
        DWORD error = GetLastError();
        if (error == ERROR_FILE_NOT_FOUND) { *member = 0; *active = 0; *absent = 1; return 1; }
        printf("{\"ok\":false,\"stage\":\"OpenJobObject\",\"win32_error\":%lu}\n", error);
        return 0;
    }
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION info;
    if (!QueryInformationJobObject(job, JobObjectBasicAccountingInformation, &info, sizeof(info), NULL)) {
        DWORD error = GetLastError(); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"QueryInformationJobObject\",\"win32_error\":%lu}\n", error); return 0;
    }
    *active = info.ActiveProcesses; *absent = 0; *member = 0;
    if (process && !IsProcessInJob(process, job, (PBOOL)member)) {
        DWORD error = GetLastError(); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"IsProcessInJob\",\"win32_error\":%lu}\n", error); return 0;
    }
    CloseHandle(job); return 1;
}
static JOBOBJECT_BASIC_PROCESS_ID_LIST *query_job_process_ids(HANDLE job, DWORD expected_active, DWORD *count) {
    const size_t bytes = sizeof(JOBOBJECT_BASIC_PROCESS_ID_LIST) +
        (ET21_MAX_JOB_PROCESS_IDS - 1u) * sizeof(ULONG_PTR);
    JOBOBJECT_BASIC_PROCESS_ID_LIST *ids = (JOBOBJECT_BASIC_PROCESS_ID_LIST *)calloc(1, bytes);
    if (!ids) { SetLastError(ERROR_NOT_ENOUGH_MEMORY); return NULL; }
    if (!QueryInformationJobObject(job, JobObjectBasicProcessIdList, ids, (DWORD)bytes, NULL)) {
        DWORD error = GetLastError(); free(ids); SetLastError(error); return NULL;
    }
    if (ids->NumberOfAssignedProcesses != expected_active ||
        ids->NumberOfProcessIdsInList != expected_active ||
        ids->NumberOfProcessIdsInList > ET21_MAX_JOB_PROCESS_IDS) {
        free(ids); SetLastError(ERROR_RETRY); return NULL;
    }
    *count = ids->NumberOfProcessIdsInList;
    return ids;
}
static int job_processes(const wchar_t *generation) {
    HANDLE job = open_job(generation);
    if (!job) {
        printf("{\"ok\":false,\"stage\":\"OpenJobObject\",\"win32_error\":%lu}\n", GetLastError());
        return 0;
    }
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION accounting;
    if (!QueryInformationJobObject(job, JobObjectBasicAccountingInformation, &accounting, sizeof(accounting), NULL)) {
        DWORD error = GetLastError(); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"QueryInformationJobObject\",\"win32_error\":%lu}\n", error); return 0;
    }
    DWORD count = 0;
    JOBOBJECT_BASIC_PROCESS_ID_LIST *ids = query_job_process_ids(job, accounting.ActiveProcesses, &count);
    if (!ids) {
        DWORD error = GetLastError(); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"JobObjectBasicProcessIdList\",\"win32_error\":%lu}\n", error); return 0;
    }
    printf("{\"ok\":true,\"generation\":\"%ls\",\"active_processes\":%lu,\"process_ids\":[", generation, accounting.ActiveProcesses);
    for (DWORD i = 0; i < count; i++) printf("%s%llu", i ? "," : "", (unsigned long long)ids->ProcessIdList[i]);
    puts("]}");
    free(ids); CloseHandle(job); return 0;
}
static int process_observation(DWORD pid, uint64_t expected, const wchar_t *generation) {
    HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid);
    if (!process) {
        DWORD error = GetLastError();
        if (error != ERROR_INVALID_PARAMETER) {
            if (generation) printf("{\"ok\":false,\"stage\":\"OpenProcess\",\"operation\":\"OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION|SYNCHRONIZE)\",\"pid\":%lu,\"expected_creation_ticks\":\"%llu\",\"generation\":\"%ls\",\"win32_error\":%lu}\n", pid, (unsigned long long)expected, generation, error);
            else printf("{\"ok\":false,\"stage\":\"OpenProcess\",\"operation\":\"OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION|SYNCHRONIZE)\",\"pid\":%lu,\"expected_creation_ticks\":\"%llu\",\"generation\":null,\"win32_error\":%lu}\n", pid, (unsigned long long)expected, error);
            return 0;
        }
        int member = 0, job_absent = 0; DWORD active = 0;
        if (generation && !job_fields(generation, NULL, &member, &active, &job_absent)) return 0;
        printf("{\"ok\":true,\"pid\":%lu,\"creation_ticks\":\"0\",\"state\":\"absent\"", pid);
        if (generation) printf(",\"generation\":\"%ls\",\"job_member\":false,\"active_processes\":%lu,\"job_absent\":%s", generation, active, job_absent ? "true" : "false");
        puts("}"); return 0;
    }
    FILETIME creation, exited, kernel, user;
    if (!GetProcessTimes(process, &creation, &exited, &kernel, &user)) {
        DWORD error = GetLastError(); CloseHandle(process);
        printf("{\"ok\":false,\"stage\":\"GetProcessTimes\",\"win32_error\":%lu}\n", error); return 0;
    }
    ULARGE_INTEGER ticks; ticks.LowPart = creation.dwLowDateTime; ticks.HighPart = creation.dwHighDateTime;
    DWORD wait = WaitForSingleObject(process, 0);
    if (wait == WAIT_FAILED) {
        DWORD error = GetLastError(); CloseHandle(process);
        printf("{\"ok\":false,\"stage\":\"WaitForSingleObject\",\"win32_error\":%lu}\n", error); return 0;
    }
    if (wait != WAIT_TIMEOUT && wait != WAIT_OBJECT_0) {
        CloseHandle(process); printf("{\"ok\":false,\"stage\":\"WaitForSingleObject\",\"wait_result\":%lu}\n", wait); return 0;
    }
    const wchar_t *state = expected && ticks.QuadPart != expected ? L"reused" : (wait == WAIT_OBJECT_0 ? L"exited" : L"running");
    int member = 0, job_absent = 0; DWORD active = 0;
    if (generation && !job_fields(generation, process, &member, &active, &job_absent)) { CloseHandle(process); return 0; }
    printf("{\"ok\":true,\"pid\":%lu,\"creation_ticks\":\"%llu\",\"state\":\"%ls\"", pid, (unsigned long long)ticks.QuadPart, state);
    if (generation) printf(",\"generation\":\"%ls\",\"job_member\":%s,\"active_processes\":%lu,\"job_absent\":%s", generation, member ? "true" : "false", active, job_absent ? "true" : "false");
    puts("}"); CloseHandle(process); return 0;
}
static int job_observation(const wchar_t *generation) {
    int member = 0, absent = 0; DWORD active = 0;
    if (!job_fields(generation, NULL, &member, &active, &absent)) return 0;
    printf("{\"ok\":true,\"generation\":\"%ls\",\"active_processes\":%lu,\"job_absent\":%s}\n", generation, active, absent ? "true" : "false"); return 0;
}
static int job_smoke(const wchar_t *generation) {
    wchar_t job_name[64], command[512];
    if (swprintf_s(job_name, _countof(job_name), L"Local\\EmuTrim-v1-%ls", generation) < 0) return invalid();
    SetLastError(ERROR_SUCCESS);
    HANDLE job = CreateJobObjectW(NULL, job_name);
    if (!job || GetLastError() == ERROR_ALREADY_EXISTS) { if (job) CloseHandle(job); puts("{\"ok\":false,\"stage\":\"CreateJobObjectW\"}"); return 0; }
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {0};
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if (!SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits, sizeof(limits))) {
        DWORD error = GetLastError(); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"SetInformationJobObject\",\"win32_error\":%lu}\n", error); return 0;
    }
    wchar_t system_dir[MAX_PATH]; UINT length = GetSystemDirectoryW(system_dir, _countof(system_dir));
    if (!length || length >= _countof(system_dir) || swprintf_s(command, _countof(command), L"\"%ls\\cmd.exe\" /d /c ping -n 30 127.0.0.1 > nul", system_dir) < 0) { CloseHandle(job); return invalid(); }
    STARTUPINFOW startup = {0}; startup.cb = sizeof(startup); PROCESS_INFORMATION child = {0};
    if (!CreateProcessW(NULL, command, NULL, NULL, FALSE, CREATE_SUSPENDED | CREATE_BREAKAWAY_FROM_JOB, NULL, NULL, &startup, &child)) {
        DWORD error = GetLastError(); CloseHandle(job); printf("{\"ok\":false,\"stage\":\"CreateProcessW\",\"win32_error\":%lu}\n", error); return 0;
    }
    if (!AssignProcessToJobObject(job, child.hProcess)) {
        DWORD error = GetLastError(); TerminateProcess(child.hProcess, 2); WaitForSingleObject(child.hProcess, 5000); CloseHandle(child.hThread); CloseHandle(child.hProcess); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"AssignProcessToJobObject\",\"win32_error\":%lu}\n", error); return 0;
    }
    if (ResumeThread(child.hThread) == (DWORD)-1) {
        DWORD error = GetLastError(); TerminateJobObject(job, 3); WaitForSingleObject(child.hProcess, 5000); CloseHandle(child.hThread); CloseHandle(child.hProcess); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"ResumeThread\",\"win32_error\":%lu}\n", error); return 0;
    }
    Sleep(100);
    int member = 0, absent = 0; DWORD active = 0;
    if (!job_fields(generation, child.hProcess, &member, &active, &absent) || !member || active == 0 || absent) {
        TerminateJobObject(job, 4); WaitForSingleObject(child.hProcess, 5000); CloseHandle(child.hThread); CloseHandle(child.hProcess); CloseHandle(job);
        puts("{\"ok\":false,\"stage\":\"job-membership-smoke\"}"); return 0;
    }
    DWORD process_count = 0;
    JOBOBJECT_BASIC_PROCESS_ID_LIST *process_ids = query_job_process_ids(job, active, &process_count);
    int child_listed = 0;
    DWORD process_list_error = 0;
    if (process_ids) {
        for (DWORD i = 0; i < process_count; i++) if (process_ids->ProcessIdList[i] == child.dwProcessId) child_listed = 1;
        free(process_ids);
        if (!child_listed) process_list_error = ERROR_INVALID_DATA;
    } else process_list_error = GetLastError();
    if (!child_listed) {
        BOOL terminated = TerminateJobObject(job, 5);
        DWORD termination_error = terminated ? 0 : GetLastError();
        DWORD wait_result = WaitForSingleObject(child.hProcess, 5000);
        CloseHandle(child.hThread); CloseHandle(child.hProcess); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"job-process-list-smoke\",\"win32_error\":%lu,\"job_termination_ok\":%s,\"job_termination_error\":%lu,\"child_wait_result\":%lu}\n", process_list_error, terminated ? "true" : "false", termination_error, wait_result); return 0;
    }
    DWORD before = active;
    BOOL terminated = TerminateJobObject(job, 0);
    DWORD termination_error = terminated ? 0 : GetLastError();
    DWORD child_wait = WaitForSingleObject(child.hProcess, 5000);
    if (!terminated || child_wait != WAIT_OBJECT_0) {
        CloseHandle(child.hThread); CloseHandle(child.hProcess); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"TerminateJobObject\",\"win32_error\":%lu,\"child_wait_result\":%lu}\n", termination_error, child_wait); return 0;
    }
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION info;
    if (!QueryInformationJobObject(job, JobObjectBasicAccountingInformation, &info, sizeof(info), NULL)) {
        DWORD error = GetLastError(); CloseHandle(child.hThread); CloseHandle(child.hProcess); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"QueryInformationJobObject\",\"win32_error\":%lu}\n", error); return 0;
    }
    CloseHandle(child.hThread); CloseHandle(child.hProcess); CloseHandle(job);
    printf("{\"ok\":true,\"generation\":\"%ls\",\"job_member\":true,\"active_before\":%lu,\"active_after\":%lu,\"process_count\":%lu,\"child_process_listed\":true}\n", generation, before, (unsigned long)info.ActiveProcesses, process_count); return 0;
}
static int pair_lock_observation(const wchar_t *path) {
    // Must match RESERVATION_LOCK_OFFSET in src/reservation/acquisition_windows.rs.
    const DWORD RESERVATION_LOCK_OFFSET = 16 * 1024;
    const DWORD RESERVATION_LOCK_LENGTH = 1;
    HANDLE file = CreateFileW(path, GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, NULL);
    if (file == INVALID_HANDLE_VALUE) { printf("{\"ok\":false,\"stage\":\"CreateFileW\",\"win32_error\":%lu}\n", GetLastError()); return 0; }
    OVERLAPPED overlapped = {0};
    overlapped.Offset = RESERVATION_LOCK_OFFSET;
    if (!LockFileEx(file, LOCKFILE_FAIL_IMMEDIATELY | LOCKFILE_EXCLUSIVE_LOCK, 0, RESERVATION_LOCK_LENGTH, 0, &overlapped)) {
        DWORD error = GetLastError(); CloseHandle(file);
        if (error == ERROR_LOCK_VIOLATION) { puts("{\"ok\":true,\"locked\":true}"); return 0; }
        printf("{\"ok\":false,\"stage\":\"LockFileEx\",\"win32_error\":%lu}\n", error); return 0;
    }
    if (!UnlockFileEx(file, 0, RESERVATION_LOCK_LENGTH, 0, &overlapped)) { DWORD error = GetLastError(); CloseHandle(file); printf("{\"ok\":false,\"stage\":\"UnlockFileEx\",\"win32_error\":%lu}\n", error); return 0; }
    CloseHandle(file); puts("{\"ok\":true,\"locked\":false}"); return 0;
}
int wmain(int argc, wchar_t **argv) {
    if ((argc == 4 || argc == 5) && _wcsicmp(argv[1], L"process") == 0) {
        uint64_t pid, expected; if (!parse_u64(argv[2], &pid) || !pid || pid > MAXDWORD || !parse_u64(argv[3], &expected)) return invalid();
        if (argc == 5 && !valid_generation(argv[4])) return invalid();
        return process_observation((DWORD)pid, expected, argc == 5 ? argv[4] : NULL);
    }
    if (argc == 3 && _wcsicmp(argv[1], L"job") == 0 && valid_generation(argv[2])) return job_observation(argv[2]);
    if (argc == 3 && _wcsicmp(argv[1], L"job-processes") == 0 && valid_generation(argv[2])) return job_processes(argv[2]);
    if (argc == 3 && _wcsicmp(argv[1], L"job-smoke") == 0 && valid_generation(argv[2])) return job_smoke(argv[2]);
    if (argc == 3 && _wcsicmp(argv[1], L"pair-lock") == 0) return pair_lock_observation(argv[2]);
    return invalid();
}

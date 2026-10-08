#define _WIN32_WINNT 0x0601
#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <wchar.h>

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
static int process_observation(DWORD pid, uint64_t expected, const wchar_t *generation) {
    HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid);
    if (!process) {
        DWORD error = GetLastError();
        if (error != ERROR_INVALID_PARAMETER) {
            printf("{\"ok\":false,\"stage\":\"OpenProcess\",\"win32_error\":%lu}\n", error); return 0;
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
    DWORD before = active;
    if (!TerminateJobObject(job, 0) || WaitForSingleObject(child.hProcess, 5000) != WAIT_OBJECT_0) {
        DWORD error = GetLastError(); CloseHandle(child.hThread); CloseHandle(child.hProcess); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"TerminateJobObject\",\"win32_error\":%lu}\n", error); return 0;
    }
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION info;
    if (!QueryInformationJobObject(job, JobObjectBasicAccountingInformation, &info, sizeof(info), NULL)) {
        DWORD error = GetLastError(); CloseHandle(child.hThread); CloseHandle(child.hProcess); CloseHandle(job);
        printf("{\"ok\":false,\"stage\":\"QueryInformationJobObject\",\"win32_error\":%lu}\n", error); return 0;
    }
    CloseHandle(child.hThread); CloseHandle(child.hProcess); CloseHandle(job);
    printf("{\"ok\":true,\"generation\":\"%ls\",\"job_member\":true,\"active_before\":%lu,\"active_after\":%lu}\n", generation, before, (unsigned long)info.ActiveProcesses); return 0;
}
static int pair_lock_observation(const wchar_t *path) {
    HANDLE file = CreateFileW(path, GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, NULL);
    if (file == INVALID_HANDLE_VALUE) { printf("{\"ok\":false,\"stage\":\"CreateFileW\",\"win32_error\":%lu}\n", GetLastError()); return 0; }
    OVERLAPPED overlapped = {0};
    if (!LockFileEx(file, LOCKFILE_FAIL_IMMEDIATELY | LOCKFILE_EXCLUSIVE_LOCK, 0, 1, 0, &overlapped)) {
        DWORD error = GetLastError(); CloseHandle(file);
        if (error == ERROR_LOCK_VIOLATION) { puts("{\"ok\":true,\"locked\":true}"); return 0; }
        printf("{\"ok\":false,\"stage\":\"LockFileEx\",\"win32_error\":%lu}\n", error); return 0;
    }
    if (!UnlockFileEx(file, 0, 1, 0, &overlapped)) { DWORD error = GetLastError(); CloseHandle(file); printf("{\"ok\":false,\"stage\":\"UnlockFileEx\",\"win32_error\":%lu}\n", error); return 0; }
    CloseHandle(file); puts("{\"ok\":true,\"locked\":false}"); return 0;
}
int wmain(int argc, wchar_t **argv) {
    if ((argc == 4 || argc == 5) && _wcsicmp(argv[1], L"process") == 0) {
        uint64_t pid, expected; if (!parse_u64(argv[2], &pid) || !pid || pid > MAXDWORD || !parse_u64(argv[3], &expected)) return invalid();
        if (argc == 5 && !valid_generation(argv[4])) return invalid();
        return process_observation((DWORD)pid, expected, argc == 5 ? argv[4] : NULL);
    }
    if (argc == 3 && _wcsicmp(argv[1], L"job") == 0 && valid_generation(argv[2])) return job_observation(argv[2]);
    if (argc == 3 && _wcsicmp(argv[1], L"job-smoke") == 0 && valid_generation(argv[2])) return job_smoke(argv[2]);
    if (argc == 3 && _wcsicmp(argv[1], L"pair-lock") == 0) return pair_lock_observation(argv[2]);
    return invalid();
}

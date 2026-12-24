// Per-process disk accounting on macOS. These counters exclude cached reads.
#include <libproc.h>
#include <stdint.h>
#include <sys/resource.h>

int process_disk_io(int pid, uint64_t *out) {
    struct rusage_info_v4 info = {0};
    if (proc_pid_rusage(pid, RUSAGE_INFO_V4, (rusage_info_t *)&info) != 0)
        return -1;
    out[0] = info.ri_diskio_bytesread;
    out[1] = info.ri_diskio_byteswritten;
    return 0;
}

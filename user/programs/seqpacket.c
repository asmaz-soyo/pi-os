// AF_UNIX の SOCK_SEQPACKET:つながったソケットで、メッセージの区切りを保つ。
// 1 回の send が 1 つのメッセージになり、recv は 1 つだけ読む(入りきらない分は捨てる)。
// Rust の std は、fork + exec で子を作るとき、exec に失敗した errno を親に返すのにこれを使う。
// ついでに、AF_UNIX のストリームも SOCK_NONBLOCK なら待たない。
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

static void show(const char *what, long r) {
    printf("%s: %ld %s\n", what, r, r >= 0 ? "ok" : strerror(errno));
}

int main(void) {
    int sv[2];
    char buf[16];
    show("socketpair", socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, sv));
    int type = 0;
    socklen_t len = sizeof type;
    getsockopt(sv[0], SOL_SOCKET, SO_TYPE, &type, &len);
    printf("SO_TYPE is SEQPACKET: %d\n", type == SOCK_SEQPACKET);

    // 区切りが保たれる
    send(sv[0], "a", 1, 0);
    send(sv[0], "bb", 2, 0);
    send(sv[0], "hello", 5, 0);
    show("recv 1", recv(sv[1], buf, sizeof buf, 0));
    show("recv 2", recv(sv[1], buf, sizeof buf, 0));
    // 入りきらない分は捨てる(次の recv は次のメッセージ)
    show("recv 2 of 5", recv(sv[1], buf, 2, 0));
    printf("got [%.2s]\n", buf);
    send(sv[0], "next", 4, 0);
    show("recv next", recv(sv[1], buf, sizeof buf, 0));
    // 空のメッセージも 1 つ
    send(sv[0], "", 0, 0);
    show("recv empty", recv(sv[1], buf, sizeof buf, 0));
    // 待たない
    show("recv nothing (DONTWAIT)", recv(sv[1], buf, sizeof buf, MSG_DONTWAIT));
    fcntl(sv[1], F_SETFL, O_NONBLOCK);
    show("read nothing (O_NONBLOCK)", read(sv[1], buf, sizeof buf));
    fcntl(sv[1], F_SETFL, 0);

    // Rust の std と同じ使い方:子が exec に失敗したら 8 バイトを書いて終わる。成功なら閉じるだけ
    pid_t pid = fork();
    if (pid == 0) {
        close(sv[1]);
        execl("/nonexistent/program", "x", (char *)NULL);
        unsigned char msg[8] = {0, 0, 0, (unsigned char)errno, 'N', 'O', 'E', 'X'};
        write(sv[0], msg, sizeof msg);
        _exit(1);
    }
    close(sv[0]);
    unsigned char got[8];
    show("read the child's report", read(sv[1], got, sizeof got));
    printf("errno from child: %d, footer %.4s\n", got[3], (char *)got + 4);
    waitpid(pid, NULL, 0);
    // 書く側が全部閉じた:終わり(0)
    show("read after close", read(sv[1], buf, sizeof buf));
    show("send to closed", send(sv[1], "x", 1, MSG_NOSIGNAL));
    close(sv[1]);

    // ストリームも、SOCK_NONBLOCK なら待たない
    socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, sv);
    show("stream read nothing", read(sv[1], buf, sizeof buf));
    show("stream recv nothing", recv(sv[1], buf, sizeof buf, 0));
    write(sv[0], "xyz", 3);
    show("stream read some", read(sv[1], buf, sizeof buf));
    close(sv[0]);
    close(sv[1]);
    return 0;
}

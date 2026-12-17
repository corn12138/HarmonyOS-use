#pragma once

#include <arpa/inet.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <deque>
#include <fstream>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace mirror {
enum Phase { Closed = -1, Congested = -2, CaptureError = -3, Idle = 0, Waiting, Paired, Authorizing, Sharing };

class Channel {
    using Clock = std::chrono::steady_clock;
    using Packet = std::vector<uint8_t>;
    static constexpr size_t MaxBytes = 4 * 1024 * 1024;
    std::atomic<int> phase{Idle};
    std::thread worker;
    std::mutex mutex;
    std::condition_variable ready;
    std::deque<Packet> queue;
    size_t bytes = 0;

    static bool Send(int fd, const uint8_t *data, size_t length)
    {
        while (length > 0) {
            auto sent = send(fd, data, length, MSG_NOSIGNAL);
            if (sent <= 0) return false;
            data += sent;
            length -= sent;
        }
        return true;
    }

    int Authenticate(int server, const std::string &secret)
    {
        auto deadline = Clock::now() + std::chrono::seconds(90);
        pollfd p{server, POLLIN, 0};
        while (phase == Waiting && Clock::now() < deadline) {
            int result = poll(&p, 1, 60);
            if (result < 0) break;
            if (!result) continue;
            int fd = accept(server, nullptr, nullptr);
            if (fd < 0) break;
            timeval limit{0, 250000};
            std::string reply(secret.size(), ' ');
            if (setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof(limit)) == 0 &&
                setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &limit, sizeof(limit)) == 0 &&
                recv(fd, reply.data(), reply.size(), MSG_WAITALL) == static_cast<ssize_t>(secret.size()) &&
                reply == secret && Send(fd, reinterpret_cast<const uint8_t *>("HMV1"), 4) &&
                Advance(Waiting, Paired)) return fd;
            close(fd);
        }
        return -1;
    }

    void Pump(int fd)
    {
        auto deadline = Clock::now() + std::chrono::seconds(90);
        pollfd p{fd, POLLIN, 0};
        while (phase >= Paired && poll(&p, 1, 0) == 0) {
            if (phase != Sharing && Clock::now() > deadline) break;
            std::unique_lock<std::mutex> lock(mutex);
            ready.wait_for(lock, std::chrono::milliseconds(50), [this] {
                return phase < Paired || (phase == Sharing && !queue.empty());
            });
            if (phase != Sharing || queue.empty()) continue;
            Packet data = std::move(queue.front());
            queue.pop_front();
            bytes -= data.size();
            lock.unlock();
            if (phase != Sharing || !Send(fd, data.data(), data.size())) break;
        }
    }

public:
    ~Channel() { Stop(); }

    int Status() const { return phase; }
    bool Advance(int from, int to) { return phase.compare_exchange_strong(from, to); }
    void Fail(int reason)
    {
        int old = phase;
        while (old > Idle && !Advance(old, reason)) old = phase;
        ready.notify_one();
    }
    void Stop()
    {
        phase = Idle;
        ready.notify_one();
        if (worker.joinable()) worker.join();
        std::lock_guard<std::mutex> lock(mutex);
        queue.clear();
        bytes = 0;
    }

    std::string Prepare()
    {
        Stop();
        unsigned char random[8];
        if (!std::ifstream("/dev/urandom", std::ios::binary).read(reinterpret_cast<char *>(random), sizeof(random))) return {};
        std::string secret;
        for (unsigned char c : random) {
            secret += "0123456789abcdef"[c >> 4];
            secret += "0123456789abcdef"[c & 15];
        }
        sockaddr_in address{};
        address.sin_family = AF_INET;
        address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        socklen_t size = sizeof(address);
        int server = socket(AF_INET, SOCK_STREAM, 0);
        if (server < 0) return {};
        if (bind(server, reinterpret_cast<sockaddr *>(&address), size) ||
            getsockname(server, reinterpret_cast<sockaddr *>(&address), &size) || listen(server, 1)) {
            close(server);
            return {};
        }
        phase = Waiting;
        worker = std::thread([this, server, secret] {
            int fd = Authenticate(server, secret);
            close(server);
            if (fd >= 0) {
                Pump(fd);
                close(fd);
            }
            Fail(Closed);
        });
        return std::to_string(ntohs(address.sin_port)) + "-" + secret;
    }

    void Enqueue(const uint8_t *data, size_t size)
    {
        std::lock_guard<std::mutex> lock(mutex);
        if (phase < Authorizing || !size) return;
        // Preserve codec configuration and reference frames. Restart at a clean
        // sequence header if the receiver cannot keep up with the bounded queue.
        if (queue.size() >= 12 || size > MaxBytes - bytes) {
            Fail(Congested);
            return;
        }
        queue.emplace_back(data, data + size);
        bytes += size;
        ready.notify_one();
    }
};
}

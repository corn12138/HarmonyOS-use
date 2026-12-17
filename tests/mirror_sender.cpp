// Host harness for the same bounded TCP sender compiled into the debug HAP.
#include "../examples/mirror/entry/src/main/cpp/channel.h"
#include <iostream>

int main()
{
    mirror::Channel channel;
    auto code = channel.Prepare();
    if (code.empty()) return 1;
    std::cout << code << std::endl;
    for (int i = 0; i < 9000 && channel.Status() == mirror::Waiting; ++i) {
        std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
    if (!channel.Advance(mirror::Paired, mirror::Authorizing)) return 2;
    std::string input;
    while (std::getline(std::cin, input)) {
        if (input == "start") {
            if (!channel.Advance(mirror::Authorizing, mirror::Sharing)) return 3;
        } else if (input == "status") {
            std::cout << channel.Status() << std::endl;
        } else if (input == "stop") {
            channel.Stop();
            return 0;
        } else {
            std::vector<uint8_t> packet(std::stoul(input));
            if (!std::cin.read(reinterpret_cast<char *>(packet.data()), packet.size())) return 4;
            channel.Enqueue(packet.data(), packet.size());
        }
    }
    return 0;
}

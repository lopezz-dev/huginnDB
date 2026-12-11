// See ovpn_shim.h. The OpenVPN 3 core is meant to be compiled as a single
// translation unit, so ovpncli.cpp is included here.

// The core's logging goes through ClientAPI::OpenVPNClient::log(), which hands
// it to the embedder; LogBaseSimple (which would print to stdout) is only the
// fallback type the core needs declared, and nothing here instantiates it.
#define OPENVPN_LOG_GLOBAL
#include <openvpn/log/logbasesimple.hpp>
#define OPENVPN_CORE_API_VISIBILITY_HIDDEN

#include <client/ovpncli.cpp>

#include <openvpn/tun/builder/capture.hpp>
#include <openvpn/tun/client/tunprop.hpp>
#include <openvpn/tun/extern/config.hpp>

#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "ovpn_shim.h"

using namespace openvpn;

namespace {

void copy_str(char *dst, size_t dst_len, const std::string &src)
{
    if (!dst || dst_len == 0)
        return;
    const size_t n = std::min(dst_len - 1, src.size());
    std::memcpy(dst, src.data(), n);
    dst[n] = '\0';
}

class ExtTunClient;

// Shared between the OpenVPN thread and whoever calls ovpn_shim_send.
// `io` is guarded by `mu`; `tun` is only touched on the OpenVPN thread.
struct Link
{
    std::mutex mu;
    openvpn_io::io_context *io = nullptr;
    ExtTunClient *tun = nullptr;
};

// The IPv4 DNS servers a captured configuration holds, comma-separated.
std::string dns4_of(const TunBuilderCapture &cap)
{
    std::string out;
    for (const auto &[priority, server] : cap.dns_options.servers)
    {
        for (const auto &addr : server.addresses)
        {
            try
            {
                if (IP::Addr(addr.address).version() != IP::Addr::V4)
                    continue;
            }
            catch (const std::exception &)
            {
                continue;
            }
            if (!out.empty())
                out += ',';
            out += addr.address;
        }
    }
    return out;
}

class ExtTunClient : public TunClient
{
  public:
    ExtTunClient(openvpn_io::io_context &io_context,
                 TunClientParent &parent,
                 const ExternalTun::Config &conf,
                 std::shared_ptr<Link> link,
                 ovpn_callbacks cb)
        : io_context_(io_context), parent_(parent), conf_(conf), link_(std::move(link)), cb_(cb)
    {
    }

    void tun_start(const OptionList &opt, TransportClient &transcli, CryptoDCSettings &) override
    {
        try
        {
            TunBuilderCapture::Ptr cap(new TunBuilderCapture());
            TunProp::State::Ptr state(new TunProp::State());
            parent_.tun_pre_tun_config();
            TunProp::configure_builder(cap.get(),
                                       state.get(),
                                       conf_.stats.get(),
                                       transcli.server_endpoint_addr(),
                                       conf_.tun_prop,
                                       opt,
                                       nullptr,
                                       false);
            const TunBuilderCapture::RouteAddress *v4 = cap->vpn_ipv4();
            if (!v4)
                throw Exception("the server pushed no IPv4 tunnel address");
            ip4_ = v4->address;
            prefix_ = v4->prefix_length;
            mtu_ = cap->mtu > 0 ? cap->mtu : 1500;
            {
                std::lock_guard<std::mutex> g(link_->mu);
                link_->io = &io_context_;
                link_->tun = this;
            }
            const std::string dns4 = dns4_of(*cap);
            if (cb_.on_tun_up)
                cb_.on_tun_up(cb_.ctx, ip4_.c_str(), prefix_, mtu_, dns4.c_str());
            parent_.tun_connected();
        }
        catch (const std::exception &e)
        {
            parent_.tun_error(openvpn::Error::TUN_SETUP_FAILED, e.what());
        }
    }

    // A packet arrived from the VPN: hand it to the local stack.
    bool tun_send(BufferAllocated &buf) override
    {
        if (cb_.on_packet)
            cb_.on_packet(cb_.ctx, buf.c_data(), buf.size());
        return true;
    }

    // A packet from the local stack: push it into the VPN. OpenVPN thread only.
    void inject(const std::vector<uint8_t> &pkt)
    {
        if (halted_)
            return;
        BufferAllocated buf;
        (*conf_.frame)[Frame::READ_TUN].prepare(buf);
        buf.write(pkt.data(), pkt.size());
        parent_.tun_recv(buf);
    }

    void stop() override
    {
        halted_ = true;
        std::lock_guard<std::mutex> g(link_->mu);
        if (link_->tun == this)
        {
            link_->tun = nullptr;
            link_->io = nullptr;
        }
    }
    void set_disconnect() override
    {
    }
    std::string tun_name() const override
    {
        return "huginndb-userspace";
    }
    std::string vpn_ip4() const override
    {
        return ip4_;
    }
    std::string vpn_ip6() const override
    {
        return "";
    }
    int vpn_mtu() const override
    {
        return mtu_;
    }

  private:
    openvpn_io::io_context &io_context_;
    TunClientParent &parent_;
    ExternalTun::Config conf_;
    std::shared_ptr<Link> link_;
    ovpn_callbacks cb_;
    std::string ip4_;
    int prefix_ = 0;
    int mtu_ = 1500;
    bool halted_ = false;
};

class ExtTunFactory : public TunClientFactory
{
  public:
    ExtTunFactory(const ExternalTun::Config &conf, std::shared_ptr<Link> link, ovpn_callbacks cb)
        : conf_(conf), link_(std::move(link)), cb_(cb)
    {
    }
    TunClient::Ptr new_tun_client_obj(openvpn_io::io_context &io_context,
                                      TunClientParent &parent,
                                      TransportClient *) override
    {
        return TunClient::Ptr(new ExtTunClient(io_context, parent, conf_, link_, cb_));
    }
    bool supports_epoch_data() override
    {
        return true;
    }

  private:
    ExternalTun::Config conf_;
    std::shared_ptr<Link> link_;
    ovpn_callbacks cb_;
};

class Client : public ClientAPI::OpenVPNClient
{
  public:
    Client(ovpn_callbacks cb, std::shared_ptr<Link> link) : cb_(cb), link_(std::move(link))
    {
    }

    TunClientFactory *new_tun_factory(const ExternalTun::Config &conf, const OptionList &) override
    {
        return new ExtTunFactory(conf, link_, cb_);
    }

    bool pause_on_connection_timeout() override
    {
        return false;
    }
    void event(const ClientAPI::Event &ev) override
    {
        if (cb_.on_event)
            cb_.on_event(cb_.ctx, ev.name.c_str(), ev.info.c_str(), ev.error, ev.fatal);
    }
    void acc_event(const ClientAPI::AppCustomControlMessageEvent &) override
    {
    }
    void log(const ClientAPI::LogInfo &li) override
    {
        if (cb_.on_log)
            cb_.on_log(cb_.ctx, li.text.c_str());
    }
    // A certificate held by the operating system (cryptoapicert) is not
    // supported: the agent refuses such a profile before getting here.
    void external_pki_cert_request(ClientAPI::ExternalPKICertRequest &req) override
    {
        req.error = true;
        req.errorText = "external PKI is not supported";
    }
    void external_pki_sign_request(ClientAPI::ExternalPKISignRequest &req) override
    {
        req.error = true;
        req.errorText = "external PKI is not supported";
    }

  private:
    ovpn_callbacks cb_;
    std::shared_ptr<Link> link_;
};

} // namespace

struct ovpn_shim
{
    std::shared_ptr<Link> link = std::make_shared<Link>();
    std::unique_ptr<Client> client;
};

extern "C" ovpn_shim *ovpn_shim_new(const char *config, ovpn_callbacks callbacks, ovpn_eval *eval)
{
    try
    {
        auto shim = std::make_unique<ovpn_shim>();
        shim->client = std::make_unique<Client>(callbacks, shim->link);

        ClientAPI::Config cfg;
        cfg.content = config ? config : "";
        cfg.guiVersion = "huginndb-vpn";
        cfg.connTimeout = 30;
        cfg.dco = false;
        const ClientAPI::EvalConfig ec = shim->client->eval_config(cfg);
        if (ec.error)
        {
            copy_str(eval->error, sizeof eval->error, ec.message);
            return nullptr;
        }
        if (ec.externalPki)
        {
            copy_str(eval->error,
                     sizeof eval->error,
                     "the profile uses a certificate held outside it (external PKI), which is not supported");
            return nullptr;
        }
        eval->autologin = ec.autologin ? 1 : 0;
        copy_str(eval->static_challenge, sizeof eval->static_challenge, ec.staticChallenge);
        eval->static_challenge_echo = ec.staticChallengeEcho ? 1 : 0;
        return shim.release();
    }
    catch (const std::exception &e)
    {
        copy_str(eval->error, sizeof eval->error, e.what());
        return nullptr;
    }
}

extern "C" int ovpn_shim_provide_creds(ovpn_shim *shim,
                                       const char *username,
                                       const char *password,
                                       const char *response,
                                       const char *dynamic_cookie,
                                       char *err,
                                       size_t err_len)
{
    try
    {
        ClientAPI::ProvideCreds creds;
        creds.username = username ? username : "";
        creds.password = password ? password : "";
        creds.response = response ? response : "";
        creds.dynamicChallengeCookie = dynamic_cookie ? dynamic_cookie : "";
        const ClientAPI::Status st = shim->client->provide_creds(creds);
        if (st.error)
        {
            copy_str(err, err_len, st.message);
            return -1;
        }
        return 0;
    }
    catch (const std::exception &e)
    {
        copy_str(err, err_len, e.what());
        return -1;
    }
}

extern "C" int ovpn_shim_parse_dynamic_challenge(const char *cookie,
                                                 char *challenge,
                                                 size_t challenge_len,
                                                 int *echo,
                                                 int *response_required)
{
    try
    {
        ClientAPI::DynamicChallenge dc;
        if (!cookie || !ClientAPI::OpenVPNClientHelper::parse_dynamic_challenge(cookie, dc))
            return -1;
        copy_str(challenge, challenge_len, dc.challenge);
        *echo = dc.echo ? 1 : 0;
        *response_required = dc.responseRequired ? 1 : 0;
        return 0;
    }
    catch (const std::exception &)
    {
        return -1;
    }
}

extern "C" int ovpn_shim_connect(ovpn_shim *shim, char *err, size_t err_len)
{
    try
    {
        const ClientAPI::Status st = shim->client->connect();
        {
            std::lock_guard<std::mutex> g(shim->link->mu);
            shim->link->io = nullptr;
            shim->link->tun = nullptr;
        }
        if (st.error)
        {
            copy_str(err, err_len, st.status.empty() ? st.message : st.status + ": " + st.message);
            return -1;
        }
        return 0;
    }
    catch (const std::exception &e)
    {
        copy_str(err, err_len, e.what());
        return -1;
    }
}

extern "C" int ovpn_shim_send(ovpn_shim *shim, const uint8_t *data, size_t len)
{
    std::shared_ptr<Link> link = shim->link;
    std::lock_guard<std::mutex> g(link->mu);
    if (!link->io)
        return -1;
    std::vector<uint8_t> pkt(data, data + len);
    openvpn_io::post(*link->io, [link, pkt = std::move(pkt)]() {
        if (link->tun)
            link->tun->inject(pkt);
    });
    return 0;
}

extern "C" void ovpn_shim_stop(ovpn_shim *shim)
{
    shim->client->stop();
}

extern "C" void ovpn_shim_free(ovpn_shim *shim)
{
    delete shim;
}

//! UPnP's wire formats, with no I/O: the SSDP search and its answers, a device's description, SOAP
//! calls and their answers.

/// Where SSDP searches go.
pub const GROUP: &str = "239.255.255.250";
pub const PORT: u16 = 1900;

/// A renderer found on the network.
#[derive(Clone, Debug, PartialEq)]
pub struct Renderer {
    /// Its UDN.
    pub id: String,
    pub name: String,
    /// AVTransport's control URL.
    pub transport: String,
    /// RenderingControl's, if it has one: its volume.
    pub rendering: Option<String>,
}

/// The search every media renderer answers within a second.
pub fn search() -> String {
    format!("M-SEARCH * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n")
}

/// The URL of the device's description, in its answer to the search.
pub fn location(answer: &str) -> Option<&str> {
    answer
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("location"))
        .map(|(_, url)| url.trim())
        .filter(|url| !url.is_empty())
}

/// What is between `<tag>` and `</tag>`, as written (entities and all).
pub fn text<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let from = xml.find(&open)? + open.len();
    let to = from + xml[from..].find(&format!("</{tag}>"))?;
    Some(xml[from..to].trim())
}

/// The renderer a description fetched from `location` describes; none if it has no AVTransport.
pub fn renderer(description: &str, location: &str) -> Option<Renderer> {
    let base = text(description, "URLBase").filter(|b| !b.is_empty()).unwrap_or(location);
    let control = |service: &str| {
        let kind = format!(":service:{service}:");
        description.split("<service>").skip(1).find_map(|rest| {
            let service = rest.split("</service>").next()?;
            text(service, "serviceType")?.contains(&kind).then(|| text(service, "controlURL")).flatten().map(|path| resolve(base, &unescape(path)))
        })
    };
    Some(Renderer {
        id: text(description, "UDN")?.to_string(),
        name: unescape(text(description, "friendlyName")?),
        transport: control("AVTransport")?,
        rendering: control("RenderingControl"),
    })
}

/// `path` of a description at `base`, as a whole URL.
fn resolve(base: &str, path: &str) -> String {
    if path.contains("://") {
        return path.to_string();
    }
    let host = base.find("://").map_or(0, |at| at + 3);
    let origin = base[host..].find('/').map_or(base, |slash| &base[..host + slash]);
    if path.starts_with('/') {
        return format!("{origin}{path}");
    }
    let folder = base.rfind('/').filter(|&at| at >= host).map_or(origin, |at| &base[..at]);
    format!("{folder}/{path}")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn service_type(service: &str) -> String {
    format!("urn:schemas-upnp-org:service:{service}:1")
}

/// The SOAPACTION header of `action`.
pub fn soap_action(service: &str, action: &str) -> String {
    format!("\"{}#{action}\"", service_type(service))
}

/// The body that calls `action` with `args`, in their order.
pub fn envelope(service: &str, action: &str, args: &[(&str, &str)]) -> String {
    let args: String = args.iter().map(|(name, value)| format!("<{name}>{}</{name}>", escape(value))).collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{}\">{args}</u:{action}></s:Body></s:Envelope>",
        service_type(service)
    )
}

/// What tells a renderer that `url` is music of type `mime`: some refuse a URL that comes without it.
pub fn didl(url: &str, mime: &str) -> String {
    format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\"><item id=\"0\" parentID=\"-1\" restricted=\"1\"><dc:title>nori</dc:title><upnp:class>object.item.audioItem.musicTrack</upnp:class><res protocolInfo=\"http-get:*:{mime}:*\">{}</res></item></DIDL-Lite>",
        escape(url)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESCRIPTION: &str = "<?xml version=\"1.0\"?><root xmlns=\"urn:schemas-upnp-org:device-1-0\"><device>\
        <friendlyName>Living &amp; Room</friendlyName><UDN>uuid:9ab0c000</UDN><serviceList>\
        <service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType><controlURL>/AVTransport/ctrl</controlURL></service>\
        <service><serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType><controlURL>RenderingControl/ctrl</controlURL></service>\
        </serviceList></device></root>";

    #[test]
    fn an_answer_says_where_its_description_is() {
        let answer = "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=1800\r\nLocation: http://192.168.0.20:49154/MediaRenderer/desc.xml\r\nST: x\r\n\r\n";
        assert_eq!(location(answer), Some("http://192.168.0.20:49154/MediaRenderer/desc.xml"));
        assert_eq!(location("HTTP/1.1 200 OK\r\nST: x\r\n\r\n"), None);
        assert_eq!(location("HTTP/1.1 200 OK\r\nLOCATION:\r\n\r\n"), None);
    }

    #[test]
    fn a_description_gives_the_renderer_and_its_control_urls() {
        let r = renderer(DESCRIPTION, "http://192.168.0.20:49154/MediaRenderer/desc.xml").expect("a renderer");
        assert_eq!(
            r,
            Renderer {
                id: "uuid:9ab0c000".into(),
                name: "Living & Room".into(),
                transport: "http://192.168.0.20:49154/AVTransport/ctrl".into(),
                rendering: Some("http://192.168.0.20:49154/MediaRenderer/RenderingControl/ctrl".into()),
            }
        );
    }

    #[test]
    fn a_device_without_avtransport_is_no_renderer() {
        let server = DESCRIPTION.replace("AVTransport", "ContentDirectory");
        assert_eq!(renderer(&server, "http://192.168.1.2/desc.xml"), None);
    }

    #[test]
    fn a_url_base_wins_over_the_location() {
        let based = DESCRIPTION.replace("<device>", "<URLBase>http://10.0.0.5:8080/</URLBase><device>");
        let r = renderer(&based, "http://192.168.0.20:49154/desc.xml").expect("a renderer");
        assert_eq!(r.transport, "http://10.0.0.5:8080/AVTransport/ctrl");
        assert_eq!(r.rendering.as_deref(), Some("http://10.0.0.5:8080/RenderingControl/ctrl"));
    }

    #[test]
    fn paths_resolve_against_the_description() {
        assert_eq!(resolve("http://h:1/a/desc.xml", "/ctrl"), "http://h:1/ctrl");
        assert_eq!(resolve("http://h:1/a/desc.xml", "ctrl"), "http://h:1/a/ctrl");
        assert_eq!(resolve("http://h:1", "ctrl"), "http://h:1/ctrl");
        assert_eq!(resolve("http://h:1/desc.xml", "http://other/ctrl"), "http://other/ctrl");
    }

    #[test]
    fn a_call_escapes_its_arguments() {
        let url = "http://192.168.1.2:4000/a/wav?x=1&y=2";
        let body = envelope("AVTransport", "SetAVTransportURI", &[("InstanceID", "0"), ("CurrentURI", url), ("CurrentURIMetaData", &didl(url, "audio/wav"))]);
        assert!(body.contains("<u:SetAVTransportURI xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"><InstanceID>0</InstanceID><CurrentURI>http://192.168.1.2:4000/a/wav?x=1&amp;y=2</CurrentURI>"));
        // The metadata is XML inside XML: escaped once more, the URL's own `&` twice.
        assert!(body.contains("<CurrentURIMetaData>&lt;DIDL-Lite "));
        assert!(body.contains("protocolInfo=&quot;http-get:*:audio/wav:*&quot;&gt;http://192.168.1.2:4000/a/wav?x=1&amp;amp;y=2&lt;/res&gt;"));
        assert_eq!(soap_action("AVTransport", "Play"), "\"urn:schemas-upnp-org:service:AVTransport:1#Play\"");
    }

    #[test]
    fn an_answer_is_read_by_its_tag() {
        let answer = "<s:Body><u:GetTransportInfoResponse><CurrentTransportState> PLAYING </CurrentTransportState></u:GetTransportInfoResponse></s:Body>";
        assert_eq!(text(answer, "CurrentTransportState"), Some("PLAYING"));
        assert_eq!(text(answer, "CurrentVolume"), None);
    }
}

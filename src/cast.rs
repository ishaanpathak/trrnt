use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use serde_json::json;
use tokio::net::UdpSocket;

use crate::session::Runtime;

/// A service instance resolved through mDNS.
#[derive(Debug, Clone)]
struct DiscoveredDevice {
    name: String,
    ip: IpAddr,
    port: u16,
}

/// Browse for a DNS-SD service type for `wait` and collect resolved instances
/// (deduplicated by service fullname).
async fn discover_mdns(
    service_type: &str,
    wait: Duration,
) -> Result<Vec<DiscoveredDevice>, String> {
    let daemon = ServiceDaemon::new().map_err(|error| format!("mDNS unavailable: {error}"))?;
    let receiver = daemon
        .browse(service_type)
        .map_err(|error| format!("mDNS browse failed: {error}"))?;
    let deadline = tokio::time::Instant::now() + wait;
    let mut devices: HashMap<String, DiscoveredDevice> = HashMap::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, receiver.recv_async()).await {
            Ok(Ok(ServiceEvent::ServiceResolved(resolved))) => {
                let Some(ipv4) = resolved.get_addresses_v4().into_iter().next() else {
                    continue;
                };
                let name = resolved
                    .txt_properties
                    .get_property_val_str("fn")
                    .or_else(|| resolved.txt_properties.get_property_val_str("md"))
                    .unwrap_or_else(|| resolved.get_fullname())
                    .to_owned();
                devices.insert(
                    resolved.get_fullname().to_owned(),
                    DiscoveredDevice {
                        name,
                        ip: IpAddr::V4(ipv4),
                        port: resolved.get_port(),
                    },
                );
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => break,
        }
    }
    let _ = daemon.stop_browse(service_type);
    let _ = daemon.shutdown();
    let mut list: Vec<DiscoveredDevice> = devices.into_values().collect();
    list.sort_by(|left, right| left.name.cmp(&right.name).then(left.port.cmp(&right.port)));
    Ok(list)
}

fn chromecast_selected(device_name: &str, filter: &[String]) -> bool {
    if filter.iter().any(|entry| entry.eq_ignore_ascii_case("all")) {
        return true;
    }
    let lower_name = device_name.to_ascii_lowercase();
    filter
        .iter()
        .any(|entry| lower_name.contains(&entry.to_ascii_lowercase()))
}

/// Chromecast: discover `_googlecast._tcp`, connect over the Cast v2 TLS
/// channel, launch the Default Media Receiver, and load the stream URL.
pub(crate) async fn cast_chromecast(
    runtime: &Arc<Runtime>,
    filter: &[String],
    href: &str,
    title: &str,
    _subtitles_url: Option<&str>,
) -> Result<(), String> {
    let devices = discover_mdns("_googlecast._tcp.local.", Duration::from_secs(3)).await?;
    let selected: Vec<DiscoveredDevice> = devices
        .into_iter()
        .filter(|device| chromecast_selected(&device.name, filter))
        .collect();
    if selected.is_empty() {
        return Err("no matching Chromecast devices found".to_owned());
    }

    let content_type = title
        .split_once(" - ")
        .map_or("video/mp4", |(_, file_name)| {
            let guessed = mime_guess::from_path(file_name);
            guessed.first_raw().unwrap_or("video/mp4")
        })
        .to_owned();
    let href = href.to_owned();
    let title = title.to_owned();
    let cancellation = runtime.cancellation.clone();

    let join = tokio::task::spawn_blocking(move || -> Result<(), String> {
        // Devices are held in this vector so the TLS connection stays open
        // while the receiver plays.
        let mut connections = Vec::new();
        for device in selected {
            let cast = rust_cast::CastDevice::connect_without_host_verification(
                device.ip.to_string(),
                device.port,
            )
            .map_err(|error| format!("connect to {} failed: {error}", device.name))?;
            let application = cast
                .receiver
                .launch_app(&rust_cast::channels::receiver::CastDeviceApp::DefaultMediaReceiver)
                .map_err(|error| format!("launch receiver on {} failed: {error}", device.name))?;
            let media = rust_cast::channels::media::Media {
                content_id: href.clone(),
                stream_type: rust_cast::channels::media::StreamType::Buffered,
                content_type: content_type.clone(),
                metadata: Some(rust_cast::channels::media::Metadata::Generic(
                    rust_cast::channels::media::GenericMediaMetadata {
                        title: Some(title.clone()),
                        ..Default::default()
                    },
                )),
                duration: None,
            };
            cast.media
                .load(&application.transport_id, &application.session_id, &media)
                .map_err(|error| format!("load media on {} failed: {error}", device.name))?;
            connections.push(cast);
        }
        while !cancellation.is_cancelled() {
            std::thread::sleep(Duration::from_millis(200));
        }
        drop(connections);
        Ok(())
    });
    join.await
        .map_err(|error| format!("Chromecast task failed: {error}"))?
}

struct DlnaRenderer {
    friendly_name: String,
    control_url: url::Url,
}

fn element_texts(xml: &str, tag: &str) -> Vec<String> {
    let lower = xml.to_ascii_lowercase();
    let tag_lower = tag.to_ascii_lowercase();
    let open_prefix = format!("<{tag_lower}");
    let close_tag = format!("</{tag_lower}>");
    let mut results = Vec::new();
    let mut search_from = 0usize;
    while let Some(relative) = lower[search_from..].find(&open_prefix) {
        let start = search_from + relative;
        let Some(open_end_rel) = lower[start..].find('>') else {
            break;
        };
        let text_start = start + open_end_rel + 1;
        let Some(close_rel) = lower[text_start..].find(&close_tag) else {
            break;
        };
        let text = xml[text_start..text_start + close_rel].trim().to_owned();
        results.push(text);
        search_from = text_start + close_rel + close_tag.len();
        if search_from >= lower.len() {
            break;
        }
    }
    results
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Parse a UPnP device description into its AVTransport control URL.
fn parse_dlna_description(description: &str, location: &url::Url) -> Option<DlnaRenderer> {
    let friendly_name = element_texts(description, "friendlyname")
        .into_iter()
        .next()
        .unwrap_or_else(|| "DLNA device".to_owned());
    let lower = description.to_ascii_lowercase();
    let mut control_path: Option<String> = None;
    let mut search_from = 0usize;
    while let Some(relative) = lower[search_from..].find("<service>") {
        let block_start = search_from + relative;
        let Some(block_end_rel) = lower[block_start..].find("</service>") else {
            break;
        };
        let block_end = block_start + block_end_rel + "</service>".len();
        let block = &description[block_start..block_end];
        let service_type = element_texts(block, "servicetype")
            .into_iter()
            .next()
            .unwrap_or_default();
        if service_type.to_ascii_lowercase().contains("avtransport")
            && let Some(control) = element_texts(block, "controlurl").into_iter().next()
        {
            control_path = Some(control);
            break;
        }
        search_from = block_end;
    }
    let control = control_path?;
    let control_url = location.join(control.trim()).ok()?;
    Some(DlnaRenderer {
        friendly_name,
        control_url,
    })
}

async fn discover_dlna(client: &reqwest::Client) -> Result<Vec<DlnaRenderer>, String> {
    let socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|error| format!("SSDP socket failed: {error}"))?;
    let request = concat!(
        "M-SEARCH * HTTP/1.1\r\n",
        "HOST: 239.255.255.250:1900\r\n",
        "MAN: \"ssdp:discover\"\r\n",
        "MX: 3\r\n",
        "ST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n",
        "\r\n"
    );
    socket
        .send_to(request.as_bytes(), "239.255.255.250:1900")
        .await
        .map_err(|error| format!("SSDP send failed: {error}"))?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut locations: Vec<String> = Vec::new();
    let mut buffer = [0u8; 2048];
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, socket.recv_from(&mut buffer)).await {
            Ok(Ok((size, _))) => {
                let text = String::from_utf8_lossy(&buffer[..size]);
                for line in text.lines() {
                    if let Some((name, value)) = line.split_once(':')
                        && name.trim().eq_ignore_ascii_case("location")
                    {
                        let location = value.trim().to_owned();
                        if !locations.contains(&location) {
                            locations.push(location);
                        }
                    }
                }
            }
            _ => break,
        }
    }

    let mut renderers = Vec::new();
    for location in locations {
        let Ok(base_url) = url::Url::parse(&location) else {
            continue;
        };
        let Ok(response) = client.get(&location).send().await else {
            continue;
        };
        let Ok(description) = response.text().await else {
            continue;
        };
        if let Some(renderer) = parse_dlna_description(&description, &base_url) {
            renderers.push(renderer);
        }
    }
    Ok(renderers)
}

fn dlna_didl_metadata(title: &str, href: &str, mime: &str, subtitles_url: Option<&str>) -> String {
    let subtitle_res = subtitles_url.map_or_else(String::new, |url| {
        format!(
            "<res protocolInfo=\"http-get:*:text/srt:*\">{}</res>",
            xml_escape(url)
        )
    });
    format!(
        concat!(
            "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" ",
            "xmlns:dc=\"http://purl.org/dc/elements/1.1/\" ",
            "xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">",
            "<item id=\"0\" parentID=\"-1\" restricted=\"1\">",
            "<dc:title>{title}</dc:title>",
            "<upnp:class>object.item.videoItem</upnp:class>",
            "<res protocolInfo=\"http-get:*:{mime}:*\">{href}</res>",
            "{subtitle_res}",
            "</item></DIDL-Lite>"
        ),
        title = xml_escape(title),
        mime = xml_escape(mime),
        href = xml_escape(href),
        subtitle_res = subtitle_res
    )
}

async fn dlna_soap_call(
    client: &reqwest::Client,
    control_url: &url::Url,
    action: &str,
    body: String,
) -> Result<(), String> {
    let soap_action = format!("\"urn:schemas-upnp-org:service:AVTransport:1#{action}\"");
    let response = client
        .post(control_url.as_str())
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", soap_action)
        .body(body)
        .send()
        .await
        .map_err(|error| format!("DLNA {action} failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("DLNA {action} returned HTTP {}", response.status()));
    }
    Ok(())
}

/// DLNA/UPnP-AV: discover MediaRenderers over SSDP, fetch their descriptions,
/// then call SetAVTransportURI + Play on each AVTransport control URL.
pub(crate) async fn cast_dlna(
    href: &str,
    title: &str,
    mime: Option<&str>,
    subtitles_url: Option<&str>,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| format!("HTTP client failed: {error}"))?;
    let renderers = discover_dlna(&client).await?;
    if renderers.is_empty() {
        return Err("no DLNA devices found".to_owned());
    }
    let mime = mime.unwrap_or("video/mp4");
    let metadata = dlna_didl_metadata(title, href, mime, subtitles_url);
    for renderer in renderers {
        let set_uri = format!(
            concat!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>",
                "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" ",
                "s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">",
                "<s:Body><u:SetAVTransportURI xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">",
                "<InstanceID>0</InstanceID>",
                "<CurrentURI>{}</CurrentURI>",
                "<CurrentURIMetaData>{}</CurrentURIMetaData>",
                "</u:SetAVTransportURI></s:Body></s:Envelope>"
            ),
            xml_escape(href),
            xml_escape(&metadata)
        );
        dlna_soap_call(&client, &renderer.control_url, "SetAVTransportURI", set_uri)
            .await
            .map_err(|error| format!("{}: {error}", renderer.friendly_name))?;
        let play = concat!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>",
            "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" ",
            "s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">",
            "<s:Body><u:Play xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">",
            "<InstanceID>0</InstanceID><Speed>1</Speed>",
            "</u:Play></s:Body></s:Envelope>"
        )
        .to_owned();
        dlna_soap_call(&client, &renderer.control_url, "Play", play)
            .await
            .map_err(|error| format!("{}: {error}", renderer.friendly_name))?;
    }
    Ok(())
}

/// XBMC/Kodi: find JSON-RPC HTTP servers via mDNS and call `Player.Open`.
pub(crate) async fn cast_xbmc(href: &str) -> Result<(), String> {
    let devices = discover_mdns("_xbmc-jsonrpc-h._tcp.local.", Duration::from_secs(3)).await?;
    if devices.is_empty() {
        return Err("no Kodi/XBMC devices found".to_owned());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| format!("HTTP client failed: {error}"))?;
    for device in devices {
        let endpoint = format!("http://{}:{}/jsonrpc", device.ip, device.port);
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "Player.Open",
            "params": { "item": { "file": href } }
        });
        let response = client
            .post(&endpoint)
            .json(&body)
            .send()
            .await
            .map_err(|error| format!("Kodi request to {} failed: {error}", device.name))?;
        if !response.status().is_success() {
            return Err(format!(
                "Kodi at {} returned HTTP {}",
                device.name,
                response.status()
            ));
        }
    }
    Ok(())
}

/// AirPlay: discover `_airplay._tcp` receivers and POST the legacy `/play`
/// endpoint with `Content-Location`.
pub(crate) async fn cast_airplay(href: &str) -> Result<(), String> {
    let devices = discover_mdns("_airplay._tcp.local.", Duration::from_secs(3)).await?;
    if devices.is_empty() {
        return Err("no AirPlay devices found".to_owned());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| format!("HTTP client failed: {error}"))?;
    for device in devices {
        let endpoint = format!("http://{}:{}/play", device.ip, device.port);
        let body = format!("Content-Location: {href}\nStart-Position: 0.0\n");
        let response = client
            .post(&endpoint)
            .header("Content-Location", href)
            .header("Start-Position", "0.0")
            .body(body)
            .send()
            .await
            .map_err(|error| format!("AirPlay request to {} failed: {error}", device.name))?;
        if !response.status().is_success() {
            return Err(format!(
                "AirPlay at {} returned HTTP {}",
                device.name,
                response.status()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escape_covers_all_five_entities() {
        assert_eq!(
            xml_escape("<a & \"b\" 'c'>"),
            "&lt;a &amp; &quot;b&quot; &apos;c&apos;&gt;"
        );
    }

    #[test]
    fn element_texts_finds_repeated_tags() {
        let xml = "<root><friendlyName>Living Room TV</friendlyName><x><friendlyName>Two</friendlyName></x></root>";
        assert_eq!(
            element_texts(xml, "friendlyName"),
            vec!["Living Room TV", "Two"]
        );
        assert!(element_texts(xml, "missing").is_empty());
    }

    #[test]
    fn parses_dlna_description_with_relative_control_url() {
        let xml = r#"<root>
            <device><friendlyName>TV</friendlyName>
            <serviceList><service>
              <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
              <controlURL>/MediaServer/control/AVTransport</controlURL>
            </service></serviceList></device></root>"#;
        let base = url::Url::parse("http://192.168.1.20:1234/desc.xml").unwrap();
        let renderer = parse_dlna_description(xml, &base).unwrap();
        assert_eq!(renderer.friendly_name, "TV");
        assert_eq!(
            renderer.control_url.as_str(),
            "http://192.168.1.20:1234/MediaServer/control/AVTransport"
        );
    }

    #[test]
    fn didl_metadata_escapes_and_includes_subtitles() {
        let didl = dlna_didl_metadata(
            "My & Video",
            "http://x/v?a=1&b=2",
            "video/mp4",
            Some("http://x/s.srt"),
        );
        assert!(didl.contains("<dc:title>My &amp; Video</dc:title>"));
        assert!(didl.contains("http://x/v?a=1&amp;b=2"));
        assert!(didl.contains("http://x/s.srt"));
        assert!(didl.contains("video/mp4"));
    }

    #[test]
    fn chromecast_filter_matches_names_and_all() {
        let filter = vec!["living".to_owned()];
        assert!(chromecast_selected("Living Room TV", &filter));
        assert!(!chromecast_selected("Bedroom", &filter));
        let filter = vec!["all".to_owned()];
        assert!(chromecast_selected("Anything", &filter));
    }
}

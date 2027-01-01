use std::time::Instant;

use super::{Check, Duration, Path, Pipe, Value, field, invalid, json};
use crate::workflow::browser::{Page, Step};

// Run only fixed probes in an isolated world. Policy strings are JSON values.
const AUDIT: &str = r"(() => {
    const errors = [];
    if (document.documentElement.scrollWidth > innerWidth) errors.push('page wider than viewport');
    if (!document.documentElement.lang.trim()) errors.push('missing page language');
    if (!document.title.trim()) errors.push('missing page title');
    if (document.querySelector('img:not([alt]):not([aria-label]):not([aria-labelledby])'))
        errors.push('image without alternative text');
    return errors;
})()";

const HIT: &str = r"function() {
    this.scrollIntoView({block:'center', inline:'center'});
    const r = this.getBoundingClientRect();
    const x = (Math.max(0,r.left)+Math.min(innerWidth,r.right))/2;
    const y = (Math.max(0,r.top)+Math.min(innerHeight,r.bottom))/2;
    if (!this.checkVisibility({opacityProperty:true,visibilityProperty:true}) ||
        this.matches(':disabled') || this.closest('[aria-disabled=true],[inert]') ||
        !this.contains(document.elementFromPoint(x,y))) return null;
    return {x,y};
}";

impl Pipe<'_> {
    pub(super) fn walk(&mut self, page: &Page, index: usize, width: u32, dir: &Path) -> Check<()> {
        self.report.position(page.path(), width, 1);
        let target = self.call("Target.createTarget", json!({"url":"about:blank"}))?;
        let tab = field(&target, "targetId")?;
        let session = self.call(
            "Target.attachToTarget",
            json!({"targetId":tab,"flatten":true}),
        )?;
        field(&session, "sessionId")?.clone_into(&mut self.session);
        for method in [
            "Page.enable",
            "Runtime.enable",
            "Network.enable",
            "Fetch.enable",
        ] {
            self.call(method, json!({}))?;
        }
        self.call("Network.setBypassServiceWorker", json!({"bypass":true}))?;
        self.call("Network.setCacheDisabled", json!({"cacheDisabled":true}))?;
        self.call(
            "Target.setAutoAttach",
            json!({"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true}),
        )?;
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":width,"height":900,"deviceScaleFactor":1,"mobile":false}),
        )?;
        self.loaded = false;
        let nav = self.call(
            "Page.navigate",
            json!({"url":format!("{}{}",self.origin,page.path())}),
        )?;
        if nav.get("errorText").is_some() {
            // Chrome has no active page to capture after a refused navigation.
            self.report.fail("navigation failed");
        } else {
            while !self.loaded {
                let msg = self.read()?;
                self.event(&msg)?;
            }
            let frame = field(&nav, "frameId")?;
            for (i, step) in page.steps.iter().enumerate().skip(1) {
                self.report.step = i + 1;
                if !self.step(step, frame)? {
                    break;
                }
            }
            // A load event need not include an app's asynchronous fetches.
            let until = Instant::now() + Duration::from_secs(3);
            loop {
                std::thread::sleep(Duration::from_millis(100));
                self.call("Runtime.evaluate", json!({"expression":"0"}))?;
                if self.requests.is_empty() {
                    break;
                }
                if Instant::now() >= until {
                    self.report.fail("request still pending after page load");
                    break;
                }
            }
            self.audit(frame)?;
            let shot = self.call(
                "Page.captureScreenshot",
                json!({"format":"png","captureBeyondViewport":false}),
            )?;
            let data = field(&shot, "data")?;
            let ratio = if !self.report.base && self.settings.compare_base {
                self.difference(frame, index, data)?
            } else {
                None
            };
            self.report.save(dir, index, data, ratio)?;
        }
        self.session.clear();
        self.call("Target.closeTarget", json!({"targetId":tab}))?;
        self.requests.clear();
        Ok(())
    }

    fn world(&mut self, frame: &str) -> Check<Value> {
        let result = self.call(
            "Page.createIsolatedWorld",
            json!({"frameId":frame,"worldName":"factory"}),
        )?;
        Ok(result["executionContextId"].clone())
    }

    fn evaluate(&mut self, frame: &str, expression: &str) -> Check<Value> {
        let context = self.world(frame)?;
        let params = json!({
            "contextId":context,"expression":expression,"returnByValue":true,"awaitPromise":true
        });
        let result = self.call("Runtime.evaluate", params)?;
        result["result"]
            .get("value")
            .cloned()
            .ok_or_else(|| invalid().into())
    }

    fn nodes(&mut self) -> Check<Vec<Value>> {
        let mut result = self.call("Accessibility.getFullAXTree", json!({}))?;
        match result["nodes"].take() {
            Value::Array(nodes) => Ok(nodes),
            _ => Err(invalid().into()),
        }
    }

    fn audit(&mut self, frame: &str) -> Check<()> {
        let errors = self.evaluate(frame, AUDIT)?;
        for error in errors.as_array().ok_or_else(invalid)? {
            self.report.fail(error.as_str().ok_or_else(invalid)?);
        }
        for node in self.nodes()? {
            if node["ignored"] == true
                || !node["name"]["value"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .is_empty()
            {
                continue;
            }
            if matches!(
                node["role"]["value"].as_str(),
                Some(
                    "button"
                        | "checkbox"
                        | "combobox"
                        | "link"
                        | "listbox"
                        | "radio"
                        | "searchbox"
                        | "slider"
                        | "spinbutton"
                        | "switch"
                        | "textbox"
                )
            ) {
                self.report.fail("control without a name");
            }
        }
        Ok(())
    }

    fn step(&mut self, step: &Step, frame: &str) -> Check<bool> {
        match step {
            Step::Open(_) => Err(invalid().into()),
            Step::Click(s) => self.input(
                frame,
                s.role.as_deref(),
                s.name.as_deref(),
                s.css.as_deref(),
                None,
            ),
            Step::Type {
                role,
                name,
                css,
                value,
            } => self.input(
                frame,
                role.as_deref(),
                name.as_deref(),
                css.as_deref(),
                Some(value),
            ),
            Step::WaitText(text) | Step::ExpectText(text) | Step::ExpectNoText(text) => {
                let end = Instant::now() + Duration::from_secs(3);
                let absent = matches!(step, Step::ExpectNoText(_));
                let expression = format!("document.body.innerText.includes({})", json!(text));
                loop {
                    if self.evaluate(frame, &expression)?.as_bool() == Some(!absent) {
                        return Ok(true);
                    }
                    if !matches!(step, Step::WaitText(_)) || Instant::now() >= end {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
                self.report.fail(if absent {
                    "unexpected text present"
                } else {
                    "expected text missing"
                });
                Ok(false)
            }
        }
    }

    fn input(
        &mut self,
        frame: &str,
        role: Option<&str>,
        name: Option<&str>,
        css: Option<&str>,
        text: Option<&str>,
    ) -> Check<bool> {
        let context = self.world(frame)?;
        let object = if let Some(css) = css {
            let expression = format!("document.querySelector({})", json!(css));
            let result = self.call(
                "Runtime.evaluate",
                json!({"expression":expression,"contextId":context}),
            )?;
            result["result"]["objectId"].clone()
        } else {
            let Some(node) = self.nodes()?.into_iter().find(|node| {
                node["ignored"] != true
                    && node["role"]["value"].as_str() == role
                    && node["name"]["value"].as_str() == name
            }) else {
                self.report.fail("missing element");
                return Ok(false);
            };
            let result = self.call(
                "DOM.resolveNode",
                json!({"backendNodeId":node["backendDOMNodeId"],"executionContextId":context}),
            )?;
            result["object"]["objectId"].clone()
        };
        if !object.is_string() {
            self.report.fail("missing element");
            return Ok(false);
        }
        let result = self.call(
            "Runtime.callFunctionOn",
            json!({"objectId":object,"functionDeclaration":HIT,"returnByValue":true}),
        )?;
        let point = &result["result"]["value"];
        if !point.is_object() {
            self.report.fail("element is not clickable");
            return Ok(false);
        }
        for action in ["mousePressed", "mouseReleased"] {
            self.call(
                "Input.dispatchMouseEvent",
                json!({"type":action,"x":point["x"],"y":point["y"],"button":"left","clickCount":1}),
            )?;
        }
        if let Some(text) = text {
            let check = r"function(){
                return document.activeElement===this && !this.readOnly &&
                    (this.isContentEditable || this.matches('input,textarea'));
            }";
            let editable = self.call(
                "Runtime.callFunctionOn",
                json!({"objectId":object,"functionDeclaration":check,"returnByValue":true}),
            )?;
            if editable["result"]["value"] != true {
                self.report.fail("element is not editable");
                return Ok(false);
            }
            self.call("Input.insertText", json!({"text":text}))?;
        }
        Ok(true)
    }
}

// Decode in an isolated world. Never expose base pixels to application scripts.
const DIFFERENCE: &str = r"async function(a,b) {
    async function pixels(encoded) {
        const bytes = Uint8Array.from(atob(encoded), c => c.charCodeAt(0));
        const image = await createImageBitmap(new Blob([bytes],{type:'image/png'}));
        const ctx = new OffscreenCanvas(image.width,image.height).getContext('2d');
        ctx.drawImage(image,0,0);
        return new Uint32Array(ctx.getImageData(0,0,image.width,image.height).data.buffer);
    }
    const left=await pixels(a), right=await pixels(b);
    if (left.length!==right.length) return null;
    let changed=0;
    for(let i=0;i<left.length;i++) if(left[i]!==right[i]) changed++;
    return changed/left.length;
}";

impl Pipe<'_> {
    fn difference(&mut self, frame: &str, index: usize, data: &str) -> Check<Option<f64>> {
        let context = self.world(frame)?;
        let name = self.report.picture(index, "base");
        // The base page may have failed to open, which leaves nothing to compare.
        let Some(original) = self.report.originals.get(&name) else {
            return Ok(None);
        };
        let params = json!({"functionDeclaration":DIFFERENCE,"executionContextId":context,
            "arguments":[{"value":original},{"value":data}],"awaitPromise":true,"returnByValue":true});
        let result = self.call("Runtime.callFunctionOn", params)?;
        Ok(result["result"]["value"].as_f64())
    }
}

import Foundation
import CoreGraphics
import ImageIO
import Vision
import Darwin

// Text recognition for screen.read_elements. Vision runs on the user's own Mac; no image or
// text leaves the process. Boxes are returned in capture image pixels, origin top-left.

extension ArtifactStore {
    /// Loads a capture this store wrote earlier. Only `capture-<uuid>.png` names directly in
    /// the private artifact directory are accepted, opened without following links.
    func loadCapture(_ given:String)throws->CGImage{
        let name=(given as NSString).lastPathComponent
        try require(given==path+"/"+name,"InvalidArgument","capture must be an image returned by this backend's screen capture")
        try require(name.hasPrefix("capture-") && name.hasSuffix(".png"),"InvalidArgument","capture must be an image returned by this backend's screen capture")
        let id=String(name.dropFirst("capture-".count).dropLast(".png".count))
        try require(UUID(uuidString:id) != nil,"InvalidArgument","capture must be an image returned by this backend's screen capture")
        let fd=openat(root,name,O_RDONLY|O_NOFOLLOW|O_CLOEXEC)
        try require(fd>=0,"NotFound","Capture image is no longer available")
        defer{close(fd)}
        var st=stat()
        try require(fstat(fd,&st)==0 && st.st_size>0 && st.st_size<=8_388_608,"ResourceExhausted","Capture image exceeds the byte budget")
        var data=Data(count:Int(st.st_size));var offset=0
        try data.withUnsafeMutableBytes{buffer in
            while offset<buffer.count{
                let n=read(fd,buffer.baseAddress!.advanced(by:offset),buffer.count-offset)
                if n<0 && errno==EINTR{continue}
                try require(n>0,"BackendFailed","Capture image read failed");offset+=n
            }
        }
        guard let source=CGImageSourceCreateWithData(data as CFData,nil),let image=CGImageSourceCreateImageAtIndex(source,0,nil) else{
            throw SWFailure(code:"InvalidArgument",message:"Capture is not a readable PNG image")
        }
        return image
    }
}

private func pixelRect(_ normalized:CGRect,_ width:Int,_ height:Int)->[String:Double]{
    // Vision uses normalized coordinates with the origin at the bottom-left.
    let w=Double(width),h=Double(height)
    return["x":Double(normalized.minX)*w,"y":(1-Double(normalized.maxY))*h,"width":Double(normalized.width)*w,"height":Double(normalized.height)*h]
}

private func recognize(_ image:CGImage,languages:[String])async throws->[[String:Any]]{
    try await withCheckedThrowingContinuation{(continuation:CheckedContinuation<[[String:Any]],Error>) in
        DispatchQueue.global(qos:.userInitiated).async{
            let request=VNRecognizeTextRequest()
            request.recognitionLevel = .accurate
            request.usesLanguageCorrection=true
            if !languages.isEmpty{request.recognitionLanguages=languages}
            do{
                try VNImageRequestHandler(cgImage:image,options:[:]).perform([request])
            }catch{
                continuation.resume(throwing:SWFailure(code:"BackendFailed",message:"Vision text recognition failed"));return
            }
            var lines:[[String:Any]]=[]
            for observation in (request.results ?? []).prefix(2000){
                guard let candidate=observation.topCandidates(1).first else{continue}
                let text=String(candidate.string.prefix(512))
                let confidence=Double(candidate.confidence)
                var words:[[String:Any]]=[]
                // Substrings share the candidate string's indices, so each part is its range.
                for part in candidate.string.prefix(512).split(whereSeparator:{$0.isWhitespace}){
                    if let box=try? candidate.boundingBox(for:part.startIndex..<part.endIndex){
                        words.append(["text":String(part),"bounds":pixelRect(box.boundingBox,image.width,image.height),"confidence":confidence])
                    }
                }
                lines.append(["text":text,"bounds":pixelRect(observation.boundingBox,image.width,image.height),"confidence":confidence,"words":words])
            }
            continuation.resume(returning:lines)
        }
    }
}

@MainActor extension NativeHost {
    func readText(_ r:SWRequest)async throws->[String:Any]{
        guard let artifacts=artifacts else{throw SWFailure(code:"Unavailable",message:"Capture storage is not configured")}
        let languages=(r.args["languages"] as? [String] ?? []).prefix(4).map{String($0.prefix(35))}
        let capture:[String:Any]
        let image:CGImage
        if let given=r.args["capture"] as? String{
            image=try artifacts.loadCapture(given)
            capture=["path":given,"width":image.width,"height":image.height]
        }else{
            capture=try await self.capture(r)
            guard let path=capture["path"] as? String else{throw SWFailure(code:"Internal",message:"Capture path missing")}
            image=try artifacts.loadCapture(path)
        }
        try r.checkpoint()
        let lines=try await recognize(image,languages:Array(languages))
        try r.checkpoint()
        return["capture":capture,"width":image.width,"height":image.height,"lines":lines]
    }
}
